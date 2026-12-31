//! Axum HTTP server for ProjectDesign Studio:
//! - Serves the existing Web / Three.js frontend and `.glb` assets directly from Rust.
//! - Provides native `/api/health`, `/api/network-info`, `/api/styles`, `/api/guide`,
//!   `/api/export-info`, `/api/seeds*`, `/api/sessions`, `/api/sessions/{sid}`,
//!   `/api/sessions/{sid}/progress`, `/api/sessions/{sid}/logs*`, and `/api/media/{sid}/{filename}`.
//! - Transparently proxies remaining `/api/*` requests to the loopback Python AI-worker.
//! - Optionally enforces `X-API-Token` on non-loopback (Wi-Fi LAN) requests.

pub mod embedded;
pub mod routes_stage2b;
pub mod routes_stage3;

use anyhow::Context;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, patch, post, put};
use axum::{Json, Router};
use pd_core::catalog::{guide_response, room_types, styles_count, styles_response};
use pd_core::ops_journal::OpsJournal;
use pd_core::seeds::{delete_seed_entry, load_saved_seeds, random_seed, save_seed_entry, MAX_SEED_VAL};
use pd_core::session_store::{CreateSessionRequest, SessionStore};
use pd_core::{constant_time_token_eq, is_loopback_ip, AppConfig, WorkerState};
use pd_models::ModelRegistry;
use pd_worker::{WorkerError, WorkerSupervisor};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

const API_TOKEN_HEADER: &str = "x-api-token";
const WORKER_TOKEN_HEADER: &str = "x-worker-token";
const MAX_PROXY_BODY_BYTES: usize = 256 * 1024 * 1024; // 256 MiB for video/photo/mask uploads

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub worker: WorkerSupervisor,
    pub http: Client,
    pub store: SessionStore,
    pub journal: Arc<OpsJournal>,
    pub models: ModelRegistry,
}

/// Handle returned by [`bind_and_build_router`] for starting and gracefully stopping the server.
#[derive(Clone)]
pub struct ServerHandle {
    addr: SocketAddr,
    worker: WorkerSupervisor,
    shutdown: Arc<Notify>,
}

impl ServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn local_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    pub fn lan_urls(&self) -> Vec<String> {
        let port = self.addr.port();
        detect_lan_ipv4()
            .into_iter()
            .map(|ip| format!("http://{ip}:{port}"))
            .collect()
    }

    pub async fn shutdown(&self) {
        self.worker.shutdown().await;
        self.shutdown.notify_waiters();
    }
}

/// Binds the TCP listener (preferring `config.port`, falling back to ephemeral port if busy)
/// and builds the configured axum router.
pub async fn bind_and_build_router(config: AppConfig) -> anyhow::Result<(TcpListener, Router, ServerHandle)> {
    let bind_addr = config.bind_addr_string();
    let listener = match TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(err) if config.port != 0 => {
            tracing::warn!(addr = %bind_addr, error = %err, "Preferred port busy; falling back to ephemeral port");
            let fallback_host = if config.lan_mode {
                "0.0.0.0"
            } else {
                config.host.as_str()
            };
            TcpListener::bind(format!("{fallback_host}:0"))
                .await
                .with_context(|| format!("failed binding fallback listener on {fallback_host}:0"))?
        }
        Err(err) => {
            return Err(err).with_context(|| format!("failed binding listener on {bind_addr}"));
        }
    };

    let addr = listener.local_addr()?;
    let http = Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .context("failed to build reqwest HTTP client")?;

    let worker = WorkerSupervisor::new(config.clone(), http.clone());
    if config.eager_start_worker {
        if let Err(err) = worker.ensure_started().await {
            tracing::warn!(error = %err, "Eager AI-worker start failed; server stays online in degraded mode");
        }
    }

    let store = SessionStore::new(
        config.paths.media_root.clone(),
        config.paths.projects_root.clone(),
    );
    let journal = Arc::new(OpsJournal::new());
    let models = ModelRegistry::new(
        ModelRegistry::default_config_path(&config.paths.projects_root),
        http.clone(),
    );

    let state = AppState {
        config: config.clone(),
        worker: worker.clone(),
        http,
        store,
        journal,
        models,
    };

    let router = build_router(state);
    let handle = ServerHandle {
        addr,
        worker,
        shutdown: Arc::new(Notify::new()),
    };

    Ok((listener, router, handle))
}

/// Builds the axum [`Router`] with static routes, native Rust API endpoints, and AI-worker proxy.
pub fn build_router(state: AppState) -> Router {
    let paths = &state.config.paths;

    let mut api_router = Router::new()
        .route("/health", get(api_health))
        .route("/network-info", get(api_network_info))
        .route("/styles", get(api_styles))
        .route("/guide", get(api_guide))
        .route("/export-info", get(api_export_info))
        .route("/layout-catalog", get(routes_stage2b::api_layout_catalog))
        .route("/seeds", get(api_list_seeds))
        .route("/seeds/random", post(api_random_seed))
        .route("/seeds/save", post(api_save_seed))
        .route("/seeds/{seed_val}", delete(api_delete_seed))
        .route("/models/catalog", get(routes_stage2b::api_models_catalog))
        .route("/models/cache-dir", post(routes_stage2b::api_models_set_cache_dir))
        .route("/models/scan", post(routes_stage2b::api_models_scan))
        .route("/models/profiles", post(routes_stage2b::api_models_upsert_profile))
        .route(
            "/models/profiles/{profile_id}",
            delete(routes_stage2b::api_models_delete_profile),
        )
        .route("/models/active", post(routes_stage2b::api_models_set_active))
        .route("/models/test", post(routes_stage2b::api_models_test))
        .route("/models/download-preset", post(routes_stage3::api_models_download_preset))
        .route("/models/download-status", get(routes_stage3::api_models_download_status))
        .route("/models/download-cancel", post(routes_stage3::api_models_download_cancel))
        .route("/pick-model-file", post(routes_stage3::api_pick_model_file))
        .route("/pick-folder", post(routes_stage3::api_pick_folder))
        .route("/open-folder", post(routes_stage3::api_open_folder))
        .route("/{*rest}", any(proxy_to_worker));

    // Serve native session/project/media/export routes whenever the worker is disabled OR
    // when running standalone without `backend/ai_worker.py` on disk. This ensures double-clicking
    // a single `pd-tauri.exe` from any empty folder works out of the box without Python.
    let use_native_sessions = matches!(state.config.worker_mode, pd_core::WorkerMode::Disabled)
        || (matches!(state.config.worker_mode, pd_core::WorkerMode::Managed)
            && !paths.ai_worker_script.is_file());
    if use_native_sessions {
        api_router = api_router
            .route("/sessions", post(api_create_session))
            .route("/sessions/{sid}", get(api_get_session))
            .route("/sessions/{sid}/progress", get(api_get_session_progress))
            .route(
                "/sessions/{sid}/logs",
                get(api_get_session_logs).delete(api_clear_session_logs),
            )
            .route("/sessions/{sid}/logs/client", post(api_post_client_log))
            .route("/sessions/{sid}/logs/export.zip", get(routes_stage3::api_export_logs_zip))
            .route("/sessions/{sid}/floorplan", get(routes_stage3::api_get_floorplan))
            .route(
                "/sessions/{sid}/layout-gallery/collage",
                post(routes_stage3::api_create_collage),
            )
            .route(
                "/sessions/{sid}/layout-gallery/collage/{collage_id}",
                delete(routes_stage3::api_delete_collage),
            )
            .route(
                "/sessions/{sid}/pdf",
                get(routes_stage3::api_get_pdf).post(routes_stage3::api_post_pdf),
            )
            .route(
                "/sessions/{sid}/download-design",
                get(routes_stage3::api_download_design),
            )
            .route(
                "/sessions/{sid}/export-to-disk",
                post(routes_stage3::api_export_to_disk),
            )
            .route("/sessions/{sid}/undo", post(routes_stage3::api_undo))
            .route("/sessions/{sid}/media/photos", post(routes_stage2b::api_upload_photos))
            .route("/sessions/{sid}/active-variant", post(routes_stage2b::api_select_active_variant))
            .route(
                "/sessions/{sid}/layout-3d",
                get(routes_stage2b::api_get_layout_3d).post(routes_stage2b::api_save_layout_3d),
            )
            .route("/sessions/{sid}/catalogs", post(routes_stage2b::api_create_catalog))
            .route(
                "/sessions/{sid}/catalogs/{catalog_id}",
                patch(routes_stage2b::api_rename_catalog).delete(routes_stage2b::api_delete_catalog),
            )
            .route(
                "/sessions/{sid}/layout-gallery",
                delete(routes_stage2b::api_clear_gallery),
            )
            .route(
                "/sessions/{sid}/layout-gallery/reorder",
                post(routes_stage2b::api_reorder_gallery),
            )
            .route(
                "/sessions/{sid}/layout-gallery/{shot_id}",
                patch(routes_stage2b::api_update_gallery_shot)
                    .delete(routes_stage2b::api_delete_gallery_shot),
            )
            .route(
                "/sessions/{sid}/layout-gallery/{shot_id}/set-reference",
                post(routes_stage2b::api_set_gallery_reference),
            )
            .route("/sessions/{sid}/estimate", put(routes_stage2b::api_update_estimate))
            .route("/sessions/{sid}/pdf-options", put(routes_stage2b::api_update_pdf_options))
            .route("/sessions/{sid}/save-project", post(routes_stage2b::api_save_project))
            .route("/projects", get(routes_stage2b::api_list_projects))
            .route("/projects/{project_id}/load", post(routes_stage2b::api_load_project))
            .route("/projects/{project_id}", delete(routes_stage2b::api_delete_project))
            .route("/media/{sid}/{filename}", get(api_get_media));
    }

    let api_router = api_router.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        lan_auth_middleware,
    ));

    let router = Router::new()
        .route("/", get(serve_index))
        .route("/styles.css", get(serve_styles_css))
        .route("/app.js", get(serve_app_js))
        .route("/scene3d.js", get(serve_scene3d_js))
        .route("/manifest.json", get(serve_manifest_json))
        .route("/motion.css", get(serve_motion_css))
        .route("/ui-kit.js", get(serve_ui_kit_js))
        .route("/hq-models/{filename}", get(serve_hq_or_fallback_model))
        .route("/assets/{*path}", get(serve_assets_subpath))
        .route("/models/{*path}", get(serve_models_subpath))
        .route("/hq-textures/{*path}", get(serve_hq_textures_subpath))
        .route("/static/{*path}", get(serve_static_subpath))
        .nest("/api", api_router);

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    router
        .layer(DefaultBodyLimit::max(MAX_PROXY_BODY_BYTES))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Serves the router until `handle.shutdown()` is called or Ctrl+C is received.
pub async fn serve(listener: TcpListener, router: Router, handle: ServerHandle) -> anyhow::Result<()> {
    let shutdown_notify = handle.shutdown.clone();
    let worker = handle.worker.clone();

    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _ = shutdown_notify.notified() => {},
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("Ctrl+C received; shutting down");
            }
        }
        worker.shutdown().await;
    })
    .await
    .context("axum server error")
}

// ---------------------------------------------------------------------------
// Static frontend & 3D asset handlers (matching ProjectDesign App/backend/main.py)
// ---------------------------------------------------------------------------

async fn serve_index(State(state): State<AppState>) -> Response {
    serve_frontend_asset(
        state.config.paths.frontend_dir.join("index.html"),
        "index.html",
        "text/html; charset=utf-8",
    )
    .await
}

async fn serve_styles_css(State(state): State<AppState>) -> Response {
    serve_frontend_asset(
        state.config.paths.frontend_dir.join("styles.css"),
        "styles.css",
        "text/css; charset=utf-8",
    )
    .await
}

async fn serve_app_js(State(state): State<AppState>) -> Response {
    serve_frontend_asset(
        state.config.paths.frontend_dir.join("app.js"),
        "app.js",
        "application/javascript; charset=utf-8",
    )
    .await
}

async fn serve_scene3d_js(State(state): State<AppState>) -> Response {
    serve_frontend_asset(
        state.config.paths.frontend_dir.join("scene3d.js"),
        "scene3d.js",
        "application/javascript; charset=utf-8",
    )
    .await
}

async fn serve_manifest_json(State(state): State<AppState>) -> Response {
    serve_frontend_asset(
        state.config.paths.frontend_dir.join("manifest.json"),
        "manifest.json",
        "application/manifest+json; charset=utf-8",
    )
    .await
}

async fn serve_motion_css(State(state): State<AppState>) -> Response {
    serve_frontend_asset(
        state.config.paths.frontend_dir.join("motion.css"),
        "motion.css",
        "text/css; charset=utf-8",
    )
    .await
}

async fn serve_ui_kit_js(State(state): State<AppState>) -> Response {
    serve_frontend_asset(
        state.config.paths.frontend_dir.join("ui-kit.js"),
        "ui-kit.js",
        "application/javascript; charset=utf-8",
    )
    .await
}

async fn serve_assets_subpath(
    State(state): State<AppState>,
    Path(sub): Path<String>,
) -> Response {
    serve_frontend_subpath(&state.config.paths.assets_dir, "assets", &sub, "public, max-age=3600").await
}

async fn serve_models_subpath(
    State(state): State<AppState>,
    Path(sub): Path<String>,
) -> Response {
    serve_frontend_subpath(&state.config.paths.models_dir, "models", &sub, "public, max-age=3600").await
}

async fn serve_static_subpath(
    State(state): State<AppState>,
    Path(sub): Path<String>,
) -> Response {
    serve_frontend_subpath(&state.config.paths.frontend_dir, "", &sub, "no-cache").await
}

async fn serve_hq_textures_subpath(
    State(state): State<AppState>,
    Path(sub): Path<String>,
) -> Response {
    if let Some(clean) = sanitize_rel_subpath(&sub) {
        let disk_path = state.config.paths.hq_textures_dir.join(&clean);
        if disk_path.is_file() {
            if let Ok(bytes) = tokio::fs::read(&disk_path).await {
                return build_asset_response(bytes, embedded::content_type_for_path(&clean), "public, max-age=3600");
            }
        }
        if let Some(bytes) = embedded::get_hq_texture_file(&clean) {
            return build_asset_response(
                bytes.to_vec(),
                embedded::content_type_for_path(&clean),
                "public, max-age=3600",
            );
        }
    }
    (StatusCode::NOT_FOUND, Json(json!({ "detail": "Texture not found" }))).into_response()
}

async fn serve_frontend_subpath(
    disk_root: &std::path::Path,
    embed_prefix: &str,
    sub: &str,
    cache_control: &'static str,
) -> Response {
    if let Some(clean) = sanitize_rel_subpath(sub) {
        let disk_path = disk_root.join(&clean);
        if disk_path.is_file() {
            if let Ok(bytes) = tokio::fs::read(&disk_path).await {
                return build_asset_response(bytes, embedded::content_type_for_path(&clean), cache_control);
            }
        }
        let embed_key = if embed_prefix.is_empty() {
            clean.clone()
        } else {
            format!("{embed_prefix}/{clean}")
        };
        if let Some(bytes) = embedded::get_frontend_file(&embed_key) {
            return build_asset_response(
                bytes.to_vec(),
                embedded::content_type_for_path(&clean),
                cache_control,
            );
        }
    }
    (StatusCode::NOT_FOUND, Json(json!({ "detail": "Asset not found" }))).into_response()
}

fn sanitize_rel_subpath(sub: &str) -> Option<String> {
    let trimmed = sub.trim().trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return None;
    }
    Some(normalized)
}

fn build_asset_response(bytes: Vec<u8>, content_type: &'static str, cache_control: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn serve_hq_or_fallback_model(
    State(state): State<AppState>,
    Path(filename): Path<String>,
) -> Response {
    // Reject path traversal attempts; only keep bare file name.
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "Invalid model filename" })),
        )
            .into_response();
    }

    let safe_name = match std::path::Path::new(&filename).file_name().and_then(|s| s.to_str()) {
        Some(n) if !n.is_empty() => n,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Invalid model filename" })),
            )
                .into_response()
        }
    };

    let hq_path = state.config.paths.hq_models_dir.join(safe_name);
    if hq_path.is_file() {
        if let Ok(bytes) = tokio::fs::read(&hq_path).await {
            return build_asset_response(bytes, "model/gltf-binary", "public, max-age=3600");
        }
    }
    let fb_path = state.config.paths.models_dir.join(safe_name);
    if fb_path.is_file() {
        if let Ok(bytes) = tokio::fs::read(&fb_path).await {
            return build_asset_response(bytes, "model/gltf-binary", "public, max-age=3600");
        }
    }
    if let Some(bytes) = embedded::get_frontend_file(&format!("models/{safe_name}")) {
        return build_asset_response(bytes.to_vec(), "model/gltf-binary", "public, max-age=3600");
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": format!("Model '{safe_name}' not found") })),
    )
        .into_response()
}

async fn serve_frontend_asset(
    disk_path: PathBuf,
    embed_key: &'static str,
    content_type: &'static str,
) -> Response {
    if disk_path.is_file() {
        if let Ok(bytes) = tokio::fs::read(&disk_path).await {
            return build_asset_response(bytes, content_type, "no-cache");
        }
    }
    if let Some(bytes) = embedded::get_frontend_file(embed_key) {
        return build_asset_response(bytes.to_vec(), content_type, "no-cache");
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": format!("File not found: {embed_key}") })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Native Rust API endpoints
// ---------------------------------------------------------------------------

async fn api_network_info(State(state): State<AppState>) -> Json<Value> {
    let ips = detect_lan_ipv4();
    let port = state.config.port;
    let urls: Vec<String> = ips.iter().map(|ip| format!("http://{ip}:{port}")).collect();
    Json(json!({
        "port": port,
        "lan_ips": ips,
        "urls": urls,
        "lan_auth_enabled": state.config.lan_auth_enabled(),
    }))
}

async fn lan_auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: axum::middleware::Next,
) -> Response {
    // Health endpoint remains reachable for readiness checks.
    if req.uri().path() == "/health" || req.uri().path() == "/api/health" {
        return next.run(req).await;
    }
    if let Some(ConnectInfo(peer)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        if let Err(resp) = check_lan_auth(&state.config, *peer, req.headers()) {
            return resp;
        }
    }
    next.run(req).await
}

async fn api_health(State(state): State<AppState>) -> Json<Value> {
    let worker_status = state.worker.status().await;
    let mut payload = json!({
        "status": "ok",
        "app": "ProjectDesign App",
        "backend": "rust",
        "version": "2.2.0",
        "default_engine": "sd15",
        "supported_engines": ["sdxl", "sd15"],
        "styles_count": styles_count(),
        "room_types": room_types(),
        "lan_auth_enabled": state.config.lan_auth_enabled(),
        "ai_worker": worker_status,
    });

    // When managed worker is still stopped (lazy start), probe NVIDIA GPU via nvidia-smi
    // so the UI badge shows real CUDA availability immediately on launch instead of "CPU mode".
    if !matches!(worker_status.state, WorkerState::Ready | WorkerState::Disabled) {
        if let Some(gpu_info) = probe_nvidia_smi_gpu() {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("gpu".to_string(), gpu_info);
            }
        }
    }

    // If the sidecar is already active, merge its GPU / engine metadata without forcing startup.
    if matches!(worker_status.state, WorkerState::Ready) {
        if let Some((base_url, maybe_token)) = state.worker.active_endpoint().await {
            let mut req = state
                .http
                .get(format!("{base_url}/api/health"))
                .timeout(Duration::from_millis(900));
            if let Some(tok) = maybe_token {
                req = req.header(WORKER_TOKEN_HEADER, tok);
            }
            if let Ok(resp) = req.send().await {
                if resp.status().is_success() {
                    if let Ok(Value::Object(upstream_map)) = resp.json::<Value>().await {
                        if let Some(obj) = payload.as_object_mut() {
                            for (k, v) in upstream_map {
                                if k == "gpu" || k == "models_summary" {
                                    obj.insert(k, v);
                                } else {
                                    obj.entry(k).or_insert(v);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Json(payload)
}

async fn api_styles() -> Json<Value> {
    Json(styles_response())
}

async fn api_guide() -> Json<Value> {
    Json(guide_response())
}

async fn api_export_info(State(state): State<AppState>) -> Json<Value> {
    let root = &state.config.paths.default_export_root;
    let _ = tokio::fs::create_dir_all(root).await;
    Json(json!({ "default_root": root.display().to_string() }))
}

async fn api_list_seeds(State(state): State<AppState>) -> Json<Value> {
    let seeds = load_saved_seeds(&state.config.paths.saved_seeds_file);
    Json(json!({ "seeds": seeds }))
}

async fn api_random_seed() -> Json<Value> {
    Json(json!({ "seed": random_seed() }))
}

#[derive(Debug, Deserialize)]
struct SeedSavePayload {
    seed: u32,
    #[serde(default)]
    note: String,
}

async fn api_save_seed(
    State(state): State<AppState>,
    Json(req): Json<SeedSavePayload>,
) -> Response {
    if req.seed > MAX_SEED_VAL {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "seed must be <= 2147483647" })),
        )
            .into_response();
    }
    match save_seed_entry(&state.config.paths.saved_seeds_file, req.seed, &req.note) {
        Ok(seeds) => Json(json!({ "saved": true, "seeds": seeds })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": format!("Failed to save seed: {err}") })),
        )
            .into_response(),
    }
}

async fn api_delete_seed(
    State(state): State<AppState>,
    Path(seed_val): Path<u32>,
) -> Response {
    match delete_seed_entry(&state.config.paths.saved_seeds_file, seed_val) {
        Ok(seeds) => Json(json!({ "deleted": true, "seeds": seeds })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": format!("Failed to delete seed: {err}") })),
        )
            .into_response(),
    }
}

async fn api_create_session(
    State(state): State<AppState>,
    req: Option<Json<CreateSessionRequest>>,
) -> Json<Value> {
    let cfg = req.map(|Json(r)| r).unwrap_or_default();
    let rec = state.store.create_session(cfg);
    state.journal.record_op(
        Some(&rec.session_id),
        "session",
        "Сессия создана (Rust core)",
        "info",
        "backend",
        None,
        None,
    );
    Json(rec.to_client_json())
}

async fn api_get_session(
    State(state): State<AppState>,
    Path(sid): Path<String>,
) -> Response {
    match state.store.get_session(&sid) {
        Some(rec) => Json(rec.to_client_json()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": format!("Сессия '{sid}' не найдена") })),
        )
            .into_response(),
    }
}

async fn api_get_session_progress(
    State(state): State<AppState>,
    Path(sid): Path<String>,
) -> Response {
    match state.store.get_progress(&sid) {
        Some(prog) => Json(prog).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": format!("Сессия '{sid}' не найдена") })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct LogsQuery {
    limit: Option<usize>,
    level: Option<String>,
}

async fn api_get_session_logs(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Query(q): Query<LogsQuery>,
) -> Response {
    if state.store.get_session(&sid).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": format!("Сессия '{sid}' не найдена") })),
        )
            .into_response();
    }
    let entries = state
        .journal
        .get_ops(Some(&sid), q.limit.unwrap_or(250), q.level.as_deref());
    Json(json!({
        "session_id": sid,
        "gpu": { "available": false, "device": "Rust core (no local AI worker)" },
        "entries": entries,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct ClientLogPayload {
    #[serde(default = "default_client_stage")]
    stage: String,
    #[serde(default)]
    message: String,
    #[serde(default = "default_info_level")]
    level: String,
    duration_s: Option<f64>,
    details: Option<Value>,
}

fn default_client_stage() -> String {
    "client".to_string()
}
fn default_info_level() -> String {
    "info".to_string()
}

async fn api_post_client_log(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<ClientLogPayload>,
) -> Response {
    if state.store.get_session(&sid).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": format!("Сессия '{sid}' не найдена") })),
        )
            .into_response();
    }
    let entry = state.journal.record_op(
        Some(&sid),
        &req.stage,
        &req.message,
        &req.level,
        "client",
        req.duration_s,
        req.details,
    );
    Json(json!({ "logged": true, "entry": entry })).into_response()
}

async fn api_clear_session_logs(
    State(state): State<AppState>,
    Path(sid): Path<String>,
) -> Response {
    if state.store.get_session(&sid).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": format!("Сессия '{sid}' не найдена") })),
        )
            .into_response();
    }
    let removed = state.journal.clear_ops(Some(&sid));
    Json(json!({ "cleared": removed })).into_response()
}

async fn api_get_media(
    State(state): State<AppState>,
    Path((sid, filename)): Path<(String, String)>,
) -> Response {
    let Some(path) = state.store.resolve_media_path(&sid, &filename) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Файл не найден" })),
        )
            .into_response();
    };
    let content_type = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "image/png",
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CACHE_CONTROL, "no-store, max-age=0")
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Файл не найден" })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Transparent proxy to loopback Python AI-worker with optional LAN token auth
// ---------------------------------------------------------------------------

async fn proxy_to_worker(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    if let Err(resp) = check_lan_auth(&state.config, peer, req.headers()) {
        return resp;
    }

    let (base_url, worker_token) = match state.worker.ensure_started().await {
        Ok(ep) => ep,
        Err(err) => return worker_error_response(err),
    };

    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(req.uri().path());
    // When mounted under `.nest("/api", ...)`, axum strips the `/api` prefix from `req.uri()`.
    let target_url = if path_and_query.starts_with("/api/") {
        format!("{base_url}{path_and_query}")
    } else {
        format!("{base_url}/api{path_and_query}")
    };
    let target_url_for_err = path_and_query.to_string();

    let method = reqwest::Method::from_bytes(req.method().as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);

    let req_headers = req.headers().clone();
    let body_bytes = match axum::body::to_bytes(req.into_body(), MAX_PROXY_BODY_BYTES).await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "detail": format!("Request body read error: {err}") })),
            )
                .into_response()
        }
    };

    let mut upstream_req = state.http.request(method, &target_url).body(body_bytes);

    for (name, value) in &req_headers {
        if is_hop_by_hop(name) || name == header::HOST || name.as_str() == WORKER_TOKEN_HEADER {
            continue;
        }
        if let (Ok(rn), Ok(rv)) = (
            reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
            reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
        ) {
            upstream_req = upstream_req.header(rn, rv);
        }
    }

    if let Some(tok) = worker_token {
        upstream_req = upstream_req.header(WORKER_TOKEN_HEADER, tok);
    }

    let upstream_resp = match upstream_req.send().await {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "detail": format!("AI-worker proxy error: {err}"),
                    "target": target_url_for_err,
                })),
            )
                .into_response()
        }
    };

    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);

    for (name, value) in upstream_resp.headers() {
        let axum_name = match HeaderName::from_bytes(name.as_str().as_bytes()) {
            Ok(n) => n,
            Err(_) => continue,
        };
        if is_hop_by_hop(&axum_name) || axum_name == header::CONTENT_LENGTH {
            continue;
        }
        if let Ok(v) = HeaderValue::from_bytes(value.as_bytes()) {
            builder = builder.header(axum_name, v);
        }
    }

    match upstream_resp.bytes().await {
        Ok(bytes) => builder
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "detail": format!("AI-worker stream error: {err}") })),
        )
            .into_response(),
    }
}

fn check_lan_auth(config: &AppConfig, peer: SocketAddr, headers: &HeaderMap) -> Result<(), Response> {
    if is_loopback_ip(peer.ip()) {
        return Ok(());
    }
    let Some(expected) = config.api_token.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    let provided = headers
        .get(API_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if constant_time_token_eq(expected, provided) {
        return Ok(());
    }
    Err((
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "detail": "Missing or invalid X-API-Token header for LAN access",
        })),
    )
        .into_response())
}

fn worker_error_response(err: WorkerError) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "detail": err.to_string(),
            "ai_worker_unavailable": true,
        })),
    )
        .into_response()
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn parse_nvidia_smi_line(line: &str) -> Option<Value> {
    let mut parts = line.split(',').map(str::trim);
    let name = parts.next()?.to_string();
    let total_mib: f64 = parts.next()?.parse().ok()?;
    let free_mib: f64 = parts.next()?.parse().ok()?;
    if name.is_empty() || total_mib <= 0.0 {
        return None;
    }
    let total_gb = ((total_mib / 1024.0) * 10.0).round() / 10.0;
    let free_gb = ((free_mib / 1024.0) * 10.0).round() / 10.0;
    Some(json!({
        "cuda": true,
        "name": name,
        "device_name": name,
        "total_gb": total_gb,
        "vram_total_gb": total_gb,
        "free_gb": free_gb,
        "default_engine": "sd15",
        "probe_source": "nvidia-smi",
    }))
}

fn probe_nvidia_smi_gpu() -> Option<Value> {
    let mut cmd = std::process::Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=name,memory.total,memory.free",
        "--format=csv,noheader,nounits",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().find_map(parse_nvidia_smi_line)
}

fn detect_lan_ipv4() -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip();
                if !ip.is_loopback() && ip.is_ipv4() {
                    found.push(ip.to_string());
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use pd_core::{AppPaths, WorkerMode};
    use std::net::Ipv4Addr;

    async fn spawn_mock_worker() -> (String, tokio::task::JoinHandle<()>) {
        let mock = Router::new()
            .route(
                "/api/health",
                get(|| async {
                    Json(json!({
                        "status": "ok",
                        "gpu": { "available": false },
                        "default_engine": "sd15",
                        "styles_count": 16
                    }))
                }),
            )
            .route(
                "/api/echo",
                any(|req: Request| async move {
                    let method = req.method().to_string();
                    let query = req.uri().query().unwrap_or("").to_string();
                    let worker_tok = req
                        .headers()
                        .get(WORKER_TOKEN_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let body = to_bytes(req.into_body(), 1024 * 1024)
                        .await
                        .unwrap_or_default();
                    Json(json!({
                        "method": method,
                        "query": query,
                        "worker_token": worker_tok,
                        "body": String::from_utf8_lossy(&body),
                    }))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });
        (format!("http://127.0.0.1:{}", addr.port()), task)
    }

    #[tokio::test]
    async fn health_merges_external_worker_metadata() {
        let (mock_url, _task) = spawn_mock_worker().await;
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..");
        let mut cfg = AppConfig::new(AppPaths::resolve(Some(repo_root)));
        cfg.port = 0;
        cfg.worker_mode = WorkerMode::External;
        cfg.external_worker_url = Some(mock_url);
        cfg.external_worker_token = Some("w-secret".to_string());

        let (listener, router, handle) = bind_and_build_router(cfg).await.unwrap();
        let server_url = handle.local_url();
        let srv = tokio::spawn(serve(listener, router, handle.clone()));

        let resp: Value = Client::new()
            .get(format!("{server_url}/api/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        assert_eq!(resp["app"], "ProjectDesign App");
        assert_eq!(resp["backend"], "rust");
        assert_eq!(resp["default_engine"], "sd15");
        assert_eq!(resp["styles_count"], 16);

        handle.shutdown().await;
        let _ = srv.await;
    }

    #[tokio::test]
    async fn proxy_forwards_request_and_injects_worker_token() {
        let (mock_url, _task) = spawn_mock_worker().await;
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..");
        let mut cfg = AppConfig::new(AppPaths::resolve(Some(repo_root)));
        cfg.port = 0;
        cfg.worker_mode = WorkerMode::External;
        cfg.external_worker_url = Some(mock_url);
        cfg.external_worker_token = Some("internal-tok".to_string());

        let (listener, router, handle) = bind_and_build_router(cfg).await.unwrap();
        let server_url = handle.local_url();
        let srv = tokio::spawn(serve(listener, router, handle.clone()));

        let resp: Value = Client::new()
            .post(format!("{server_url}/api/echo?foo=bar"))
            .body("hello-rust")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        assert_eq!(resp["method"], "POST");
        assert_eq!(resp["query"], "foo=bar");
        assert_eq!(resp["worker_token"], "internal-tok");
        assert_eq!(resp["body"], "hello-rust");

        handle.shutdown().await;
        let _ = srv.await;
    }

    #[tokio::test]
    async fn disabled_worker_returns_503_on_api_proxy() {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..");
        let mut cfg = AppConfig::new(AppPaths::resolve(Some(repo_root)));
        cfg.port = 0;
        cfg.worker_mode = WorkerMode::Disabled;

        let (listener, router, handle) = bind_and_build_router(cfg).await.unwrap();
        let server_url = handle.local_url();
        let srv = tokio::spawn(serve(listener, router, handle.clone()));

        let res = Client::new()
            .post(format!("{server_url}/api/generate"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);

        handle.shutdown().await;
        let _ = srv.await;
    }

    #[tokio::test]
    async fn native_catalog_seeds_and_sessions_work_without_worker() {
        let tmp = std::env::temp_dir().join(format!("pd_srv_int_{}", std::process::id()));
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..");
        let mut paths = AppPaths::resolve(Some(repo_root));
        paths.media_root = tmp.join("runtime_media");
        paths.projects_root = tmp.join("saved_projects");
        paths.saved_seeds_file = tmp.join("saved_seeds.json");
        paths.default_export_root = tmp.join("Project_Results");

        let mut cfg = AppConfig::new(paths);
        cfg.port = 0;
        cfg.worker_mode = WorkerMode::Disabled;

        let (listener, router, handle) = bind_and_build_router(cfg).await.unwrap();
        let server_url = handle.local_url();
        let srv = tokio::spawn(serve(listener, router, handle.clone()));
        let client = Client::new();

        // /api/styles & /api/guide & /api/export-info
        let styles: Value = client
            .get(format!("{server_url}/api/styles"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(styles["styles"].as_array().unwrap().len(), 16);
        assert_eq!(styles["interior_edit_presets"].as_object().unwrap().len(), 7);
        assert_eq!(styles["exterior_edit_presets"].as_object().unwrap().len(), 6);

        let guide: Value = client
            .get(format!("{server_url}/api/guide"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(guide["svg"].as_str().unwrap().contains("<svg"));

        let exp: Value = client
            .get(format!("{server_url}/api/export-info"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(exp["default_root"].as_str().unwrap().contains("Project_Results"));

        // /api/seeds CRUD
        let rnd: Value = client
            .post(format!("{server_url}/api/seeds/random"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let seed_val = rnd["seed"].as_u64().unwrap();
        assert!((100..=999_999).contains(&seed_val));

        let saved: Value = client
            .post(format!("{server_url}/api/seeds/save"))
            .json(&json!({ "seed": 777, "note": "Loft" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["saved"], true);
        assert_eq!(saved["seeds"][0]["seed"], 777);

        let deleted: Value = client
            .delete(format!("{server_url}/api/seeds/777"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(deleted["deleted"], true);
        assert!(deleted["seeds"].as_array().unwrap().is_empty());

        // /api/sessions + /progress + /logs + /media
        let sess: Value = client
            .post(format!("{server_url}/api/sessions"))
            .json(&json!({ "width_m": 4.5, "length_m": 5.5 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let sid = sess["session_id"].as_str().unwrap();
        assert_eq!(sess["config"]["width_m"], 4.5);

        let prog: Value = client
            .get(format!("{server_url}/api/sessions/{sid}/progress"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(prog["active"], false);

        let log_post: Value = client
            .post(format!("{server_url}/api/sessions/{sid}/logs/client"))
            .json(&json!({ "stage": "ui", "message": "hello", "level": "info" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(log_post["logged"], true);

        let logs: Value = client
            .get(format!("{server_url}/api/sessions/{sid}/logs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(logs["entries"].as_array().unwrap().len(), 2);

        let cleared: Value = client
            .delete(format!("{server_url}/api/sessions/{sid}/logs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cleared["cleared"], 2);

        // /hq-models fallback serves real GLB from frontend/models and rejects traversal
        let glb_resp = client
            .get(format!("{server_url}/hq-models/toilet.glb"))
            .send()
            .await
            .unwrap();
        assert_eq!(glb_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            glb_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("model/gltf-binary")
        );

        // /api/layout-catalog returns all 54 items
        let lc: Value = client
            .get(format!("{server_url}/api/layout-catalog"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lc["items"].as_array().unwrap().len(), 54);

        // /api/sessions/{sid}/layout-3d GET/POST + catalogs + estimate + pdf-options + projects
        let layout: Value = client
            .get(format!("{server_url}/api/sessions/{sid}/layout-3d"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(layout["layout_3d"]["room_shape"], "rect");

        let saved_cat: Value = client
            .post(format!("{server_url}/api/sessions/{sid}/catalogs"))
            .json(&json!({ "name": "Test Cat", "style": "Loft" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cid = saved_cat["catalog"]["id"].as_str().unwrap();
        assert_eq!(saved_cat["catalogs"].as_array().unwrap().len(), 1);

        let renamed: Value = client
            .patch(format!("{server_url}/api/sessions/{sid}/catalogs/{cid}"))
            .json(&json!({ "name": "Renamed Cat" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(renamed["catalog"]["name"], "Renamed Cat");

        let est: Value = client
            .put(format!("{server_url}/api/sessions/{sid}/estimate"))
            .json(&json!({ "rows": [{ "item": "Sofa", "price_num": 50000 }] }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(est["custom_estimate_active"], true);

        let proj_saved: Value = client
            .post(format!("{server_url}/api/sessions/{sid}/save-project"))
            .json(&json!({ "title": "Integration Project", "pdf_options": { "designer_name": "Alex" } }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let pid = proj_saved["project"]["project_id"].as_str().unwrap();

        let proj_list: Value = client
            .get(format!("{server_url}/api/projects"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(proj_list["projects"].as_array().unwrap().len(), 1);

        let loaded: Value = client
            .post(format!("{server_url}/api/projects/{pid}/load"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(loaded["pdf_options"]["designer_name"], "Alex");

        let deleted_proj: Value = client
            .delete(format!("{server_url}/api/projects/{pid}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(deleted_proj["deleted"], true);

        // /api/models/catalog + download status + Stage 3 floorplan / pdf / logs zip
        let mcat: Value = client
            .get(format!("{server_url}/api/models/catalog"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mcat["builtins"].as_array().unwrap().len(), 4);
        assert!(mcat.get("download_status").is_some());

        let dl_status: Value = client
            .get(format!("{server_url}/api/models/download-status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(dl_status["download_status"]["active"], false);

        let fp_resp = client
            .get(format!("{server_url}/api/sessions/{sid}/floorplan"))
            .send()
            .await
            .unwrap();
        assert_eq!(fp_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            fp_resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        let fp_bytes = fp_resp.bytes().await.unwrap();
        assert!(fp_bytes.starts_with(b"\x89PNG"));

        let pdf_resp = client
            .post(format!("{server_url}/api/sessions/{sid}/pdf"))
            .json(&json!({ "project_title": "Test PDF", "include_floorplan": true, "include_estimate": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(pdf_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            pdf_resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/pdf")
        );
        let pdf_bytes = pdf_resp.bytes().await.unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-1.4"));

        let zip_resp = client
            .get(format!("{server_url}/api/sessions/{sid}/logs/export.zip"))
            .send()
            .await
            .unwrap();
        assert_eq!(zip_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            zip_resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/zip")
        );

        let bundle_resp = client
            .get(format!("{server_url}/api/sessions/{sid}/download-design"))
            .send()
            .await
            .unwrap();
        assert_eq!(bundle_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            bundle_resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/zip")
        );

        let exp_disk: Value = client
            .post(format!("{server_url}/api/sessions/{sid}/export-to-disk"))
            .json(&json!({ "kind": "csv" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(exp_disk["saved"], true);
        assert!(std::path::Path::new(exp_disk["path"].as_str().unwrap()).is_file());

        let undo_empty = client
            .post(format!("{server_url}/api/sessions/{sid}/undo"))
            .send()
            .await
            .unwrap();
        assert_eq!(undo_empty.status(), reqwest::StatusCode::BAD_REQUEST);

        let missing_media = client
            .get(format!("{server_url}/api/media/{sid}/nope.png"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing_media.status(), reqwest::StatusCode::NOT_FOUND);

        handle.shutdown().await;
        let _ = srv.await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_nvidia_smi_output_extracts_gpu_fields() {
        let g = parse_nvidia_smi_line("NVIDIA GeForce RTX 3080 Ti, 12288, 11059").unwrap();
        assert_eq!(g["cuda"], true);
        assert_eq!(g["name"], "NVIDIA GeForce RTX 3080 Ti");
        assert_eq!(g["total_gb"], 12.0);
        assert_eq!(g["free_gb"], 10.8);
        assert!(parse_nvidia_smi_line("invalid line").is_none());
    }

    #[test]
    fn lan_auth_allows_loopback_and_checks_remote_token() {
        let mut cfg = AppConfig::new(AppPaths::resolve(Some(PathBuf::from("C:/repo"))));
        cfg.api_token = Some("lan-secret".to_string());

        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 50000));
        let lan = SocketAddr::from((Ipv4Addr::new(192, 168, 1, 25), 50001));
        let empty = HeaderMap::new();

        assert!(check_lan_auth(&cfg, loopback, &empty).is_ok());
        assert!(check_lan_auth(&cfg, lan, &empty).is_err());

        let mut bad = HeaderMap::new();
        bad.insert(API_TOKEN_HEADER, HeaderValue::from_static("wrong"));
        assert!(check_lan_auth(&cfg, lan, &bad).is_err());

        let mut good = HeaderMap::new();
        good.insert(API_TOKEN_HEADER, HeaderValue::from_static("lan-secret"));
        assert!(check_lan_auth(&cfg, lan, &good).is_ok());
    }
}
