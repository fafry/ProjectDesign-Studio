//! Axum HTTP server handlers for Stage 2b native routes:
//! - `/api/layout-catalog`, `/api/models/*` (always native Rust)
//! - `/api/projects*`, `/api/sessions/{sid}/{layout-3d,catalogs,layout-gallery,estimate,pdf-options,active-variant,media/photos}`
//!   (active when `worker_mode == Disabled` to prevent split-brain with Python's SessionStore).

use crate::{is_loopback_ip, AppState};
use axum::extract::{ConnectInfo, Multipart, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use pd_core::layout::furniture_catalog;
use pd_core::projects::{
    delete_saved_project, list_saved_projects, load_project_from_disk, save_project_to_disk,
};
use pd_models::SaveProfileInput;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;

const MAX_PHOTO_COUNT: usize = 20;
const MAX_PHOTO_BYTES: usize = 25 * 1024 * 1024;

// ---- Always-native stateless & models endpoints ----

pub async fn api_layout_catalog() -> Json<Value> {
    Json(json!({ "items": furniture_catalog() }))
}

pub async fn api_models_catalog(State(state): State<AppState>) -> Json<Value> {
    Json(state.models.public_catalog())
}

#[derive(Debug, Deserialize)]
pub struct SetCacheDirPayload {
    pub cache_dir: String,
}

pub async fn api_models_set_cache_dir(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<SetCacheDirPayload>,
) -> Response {
    if !is_loopback_ip(peer.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Смена папки моделей доступна только в локальном запуске" })),
        )
            .into_response();
    }
    match state.models.set_cache_dir(&req.cache_dir) {
        Ok(info) => Json(json!({
            "status": "ok",
            "cache_dir_info": info,
            "catalog": state.models.public_catalog(),
        }))
        .into_response(),
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "detail": msg }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct ScanModelsPayload {
    pub folder: String,
}

pub async fn api_models_scan(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<ScanModelsPayload>,
) -> Response {
    if !is_loopback_ip(peer.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Сканирование локальных папок доступно только локально" })),
        )
            .into_response();
    }
    match state.models.add_scan_dir(&req.folder) {
        Ok(dir) => {
            let found = state.models.discover_local_models(&[dir]);
            Json(json!({
                "status": "ok",
                "discovered_local": found,
                "catalog": state.models.public_catalog(),
            }))
            .into_response()
        }
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "detail": msg }))).into_response(),
    }
}

pub async fn api_models_upsert_profile(
    State(state): State<AppState>,
    Json(req): Json<SaveProfileInput>,
) -> Response {
    match state.models.upsert_profile(req) {
        Ok(prof) => Json(json!({
            "status": "ok",
            "profile": prof,
            "catalog": state.models.public_catalog(),
        }))
        .into_response(),
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "detail": msg }))).into_response(),
    }
}

pub async fn api_models_delete_profile(
    State(state): State<AppState>,
    Path(profile_id): Path<String>,
) -> Response {
    match state.models.delete_profile(&profile_id) {
        Ok(true) => Json(json!({
            "status": "ok",
            "catalog": state.models.public_catalog(),
        }))
        .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Профиль модели не найден" })),
        )
            .into_response(),
        Err(msg) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "detail": msg }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct SetActiveModelPayload {
    #[serde(default)]
    pub profile_id: String,
}

pub async fn api_models_set_active(
    State(state): State<AppState>,
    Json(req): Json<SetActiveModelPayload>,
) -> Response {
    match state.models.set_active_profile(&req.profile_id) {
        Ok(active_id) => Json(json!({
            "status": "ok",
            "active_profile_id": active_id,
            "catalog": state.models.public_catalog(),
        }))
        .into_response(),
        Err(msg) => (StatusCode::NOT_FOUND, Json(json!({ "detail": msg }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct TestModelPayload {
    #[serde(default = "default_api_kind")]
    pub kind: String,
    #[serde(default)]
    pub model_path: String,
    #[serde(default = "default_openai_provider")]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    pub profile_id: Option<String>,
}

fn default_api_kind() -> String {
    "api".to_string()
}
fn default_openai_provider() -> String {
    "openai_compatible".to_string()
}

pub async fn api_models_test(
    State(state): State<AppState>,
    Json(req): Json<TestModelPayload>,
) -> Response {
    if req.kind == "local" {
        return match state.models.test_local_model(&req.model_path) {
            Ok(v) => Json(v).into_response(),
            Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "detail": msg }))).into_response(),
        };
    }
    let res = state
        .models
        .test_api_connection(
            &req.provider,
            &req.base_url,
            req.api_key.as_deref().unwrap_or(""),
            req.profile_id.as_deref(),
        )
        .await;
    Json(res).into_response()
}

// ---- Pure-Rust session/project/layout/catalog/gallery/estimate endpoints ----

fn not_found_session(sid: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": format!("Сессия '{sid}' не найдена") })),
    )
        .into_response()
}

pub async fn api_list_projects(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "projects": list_saved_projects(&state.config.paths.projects_root) }))
}

#[derive(Debug, Deserialize)]
pub struct SaveProjectPayload {
    #[serde(default)]
    pub title: String,
    pub pdf_options: Option<serde_json::Map<String, Value>>,
}

pub async fn api_save_project(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    req: Option<Json<SaveProjectPayload>>,
) -> Response {
    let Some(mut rec) = state.store.get_session(&sid) else {
        return not_found_session(&sid);
    };
    let title = if let Some(Json(payload)) = req {
        if let Some(opts) = payload.pdf_options {
            state.store.update_pdf_options(&sid, opts.clone());
            rec.pdf_options = opts;
        }
        payload.title
    } else {
        String::new()
    };

    match save_project_to_disk(&rec, &title, &state.config.paths.projects_root) {
        Ok(summary) => {
            if let (Some(pid), Some(t), Some(u)) = (
                summary["project_id"].as_str(),
                summary["title"].as_str(),
                summary["updated_at"].as_str(),
            ) {
                state.store.mark_saved_project(&sid, pid, t, u);
            }
            state.journal.record_op(
                Some(&sid),
                "save_project",
                &format!("Проект сохранён на диск: {}", summary["title"].as_str().unwrap_or("")),
                "info",
                "backend",
                None,
                None,
            );
            Json(json!({
                "status": "ok",
                "project": summary,
                "projects": list_saved_projects(&state.config.paths.projects_root),
            }))
            .into_response()
        }
        Err(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": format!("Не удалось сохранить проект на диск: {msg}") })),
        )
            .into_response(),
    }
}

pub async fn api_load_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Response {
    match load_project_from_disk(&project_id, &state.config.paths.projects_root, &state.store) {
        Some(rec) => {
            state.journal.record_op(
                Some(&rec.session_id),
                "load_project",
                "Проект загружен с диска",
                "info",
                "backend",
                None,
                None,
            );
            Json(rec.to_client_json()).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Сохранённый проект не найден" })),
        )
            .into_response(),
    }
}

pub async fn api_delete_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Response {
    if !delete_saved_project(&project_id, &state.config.paths.projects_root) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Сохранённый проект не найден" })),
        )
            .into_response();
    }
    Json(json!({
        "deleted": true,
        "projects": list_saved_projects(&state.config.paths.projects_root),
    }))
    .into_response()
}

pub async fn api_update_pdf_options(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(opts): Json<serde_json::Map<String, Value>>,
) -> Response {
    match state.store.update_pdf_options(&sid, opts) {
        Some(saved) => Json(json!({ "status": "ok", "pdf_options": saved })).into_response(),
        None => not_found_session(&sid),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateEstimatePayload {
    #[serde(default)]
    pub rows: Vec<Value>,
    #[serde(default)]
    pub reset_to_auto: bool,
}

pub async fn api_update_estimate(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<UpdateEstimatePayload>,
) -> Response {
    match state.store.update_estimate(&sid, req.rows, req.reset_to_auto) {
        Some(rec) => Json(json!({
            "status": "ok",
            "custom_estimate_active": rec.custom_estimate_rows.is_some(),
            "custom_estimate_rows": rec.custom_estimate_rows.unwrap_or_default(),
            "live_estimate_rows": rec.live_estimate_rows,
        }))
        .into_response(),
        None => not_found_session(&sid),
    }
}

#[derive(Debug, Deserialize)]
pub struct SelectVariantPayload {
    pub style: String,
}

pub async fn api_select_active_variant(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<SelectVariantPayload>,
) -> Response {
    match state.store.set_active_variant(&sid, &req.style) {
        Some(rec) => Json(rec.to_client_json()).into_response(),
        None => not_found_session(&sid),
    }
}

#[derive(Debug, Deserialize)]
pub struct LayoutQuery {
    #[serde(default)]
    pub reset: bool,
}

pub async fn api_get_layout_3d(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Query(q): Query<LayoutQuery>,
) -> Response {
    match state.store.get_or_init_layout_3d(&sid, q.reset) {
        Some(layout) => Json(json!({ "layout_3d": layout })).into_response(),
        None => not_found_session(&sid),
    }
}

#[derive(Debug, Deserialize)]
pub struct SaveLayoutPayload {
    pub layout_3d: Value,
}

pub async fn api_save_layout_3d(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<SaveLayoutPayload>,
) -> Response {
    match state.store.set_layout_3d(&sid, req.layout_3d) {
        Some(layout) => Json(json!({ "saved": true, "layout_3d": layout })).into_response(),
        None => not_found_session(&sid),
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateCatalogPayload {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub style: String,
}

pub async fn api_create_catalog(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<CreateCatalogPayload>,
) -> Response {
    match state.store.create_catalog(&sid, &req.name, &req.style) {
        Some((cat, rec)) => Json(json!({
            "status": "ok",
            "catalog": cat,
            "active_catalog_id": rec.active_catalog_id,
            "catalogs": rec.catalogs,
            "layout_gallery": rec.layout_gallery,
        }))
        .into_response(),
        None => not_found_session(&sid),
    }
}

#[derive(Debug, Deserialize)]
pub struct RenameCatalogPayload {
    pub name: String,
}

pub async fn api_rename_catalog(
    State(state): State<AppState>,
    Path((sid, catalog_id)): Path<(String, String)>,
    Json(req): Json<RenameCatalogPayload>,
) -> Response {
    match state.store.rename_catalog(&sid, &catalog_id, &req.name) {
        Some((cat, rec)) => Json(json!({
            "status": "ok",
            "catalog": cat,
            "catalogs": rec.catalogs,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Каталог не найден" })),
        )
            .into_response(),
    }
}

pub async fn api_delete_catalog(
    State(state): State<AppState>,
    Path((sid, catalog_id)): Path<(String, String)>,
) -> Response {
    match state.store.delete_catalog(&sid, &catalog_id) {
        Some(rec) => Json(json!({
            "deleted": true,
            "active_catalog_id": rec.active_catalog_id,
            "catalogs": rec.catalogs,
            "layout_gallery": rec.layout_gallery,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Каталог не найден" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct GalleryStyleQuery {
    pub style: Option<String>,
}

pub async fn api_delete_gallery_shot(
    State(state): State<AppState>,
    Path((sid, shot_id)): Path<(String, String)>,
    Query(q): Query<GalleryStyleQuery>,
) -> Response {
    match state.store.delete_gallery_shot(&sid, &shot_id, q.style.as_deref()) {
        Some(gallery) => Json(json!({ "deleted": true, "layout_gallery": gallery })).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Ракурс в галерее не найден" })),
        )
            .into_response(),
    }
}

pub async fn api_clear_gallery(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Query(q): Query<GalleryStyleQuery>,
) -> Response {
    match state.store.clear_gallery(&sid, q.style.as_deref()) {
        Some(gallery) => Json(json!({ "cleared": true, "layout_gallery": gallery })).into_response(),
        None => not_found_session(&sid),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateGalleryShotPayload {
    pub style: Option<String>,
    pub label: Option<String>,
    pub note: Option<String>,
    pub include_in_pdf: Option<bool>,
}

pub async fn api_update_gallery_shot(
    State(state): State<AppState>,
    Path((sid, shot_id)): Path<(String, String)>,
    Json(req): Json<UpdateGalleryShotPayload>,
) -> Response {
    match state.store.update_gallery_shot(
        &sid,
        &shot_id,
        req.style.as_deref(),
        req.label.as_deref(),
        req.note.as_deref(),
        req.include_in_pdf,
    ) {
        Some((st_k, gallery)) => Json(json!({
            "status": "ok",
            "shot_id": shot_id,
            "style": st_k,
            "layout_gallery": gallery,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Ракурс в каталоге не найден" })),
        )
            .into_response(),
    }
}

pub async fn api_set_gallery_reference(
    State(state): State<AppState>,
    Path((sid, shot_id)): Path<(String, String)>,
    Query(q): Query<GalleryStyleQuery>,
) -> Response {
    match state.store.set_gallery_reference(&sid, &shot_id, q.style.as_deref()) {
        Some((st_k, gallery)) => Json(json!({
            "status": "ok",
            "reference_id": shot_id,
            "style": st_k,
            "layout_gallery": gallery,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Ракурс в галерее не найден" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct ReorderGalleryPayload {
    pub style: Option<String>,
    #[serde(default)]
    pub shot_ids: Vec<String>,
}

pub async fn api_reorder_gallery(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<ReorderGalleryPayload>,
) -> Response {
    match state
        .store
        .reorder_gallery(&sid, req.style.as_deref(), &req.shot_ids)
    {
        Some((st_k, gallery)) => Json(json!({
            "status": "ok",
            "style": st_k,
            "layout_gallery": gallery,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Каталог ракурсов пуст" })),
        )
            .into_response(),
    }
}

pub async fn api_upload_photos(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    mut multipart: Multipart,
) -> Response {
    if state.store.get_session(&sid).is_none() {
        return not_found_session(&sid);
    }

    let mut items: Vec<(String, Vec<u8>)> = Vec::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        if items.len() >= MAX_PHOTO_COUNT {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": format!("Можно загрузить максимум {MAX_PHOTO_COUNT} фото за один раз") })),
            )
                .into_response();
        }
        let file_name = field.file_name().unwrap_or("photo.png").to_string();
        let ext = std::path::Path::new(&file_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp") {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": format!("Неподдерживаемый формат фото '{file_name}' (.{ext})") })),
            )
                .into_response();
        }
        let Ok(bytes) = field.bytes().await else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": format!("Ошибка чтения файла '{file_name}'") })),
            )
                .into_response();
        };
        if bytes.len() > MAX_PHOTO_BYTES {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "detail": format!("Файл '{file_name}' превышает 25 МБ") })),
            )
                .into_response();
        }
        if !bytes.is_empty() {
            items.push((ext, bytes.to_vec()));
        }
    }

    if items.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "Файлы фотографий не переданы" })),
        )
            .into_response();
    }

    match state.store.replace_uploaded_photos(&sid, &items) {
        Some(rec) => Json(rec.to_client_json()).into_response(),
        None => not_found_session(&sid),
    }
}
