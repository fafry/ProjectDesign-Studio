//! Axum HTTP handlers for Stage 3:
//! - Pure-Rust `pd-media`: 2D floorplan (`2300×1560` PNG), collage PNG, PDF 1.4 album, logs ZIP.
//! - `pd-models`: Hugging Face preset background download / status / cancel.
//! - Native Windows desktop dialogs (loopback-only): `/api/pick-model-file`, `/api/pick-folder`, `/api/open-folder`.

use crate::{is_loopback_ip, AppState};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pd_core::catalog::styles_response;
use pd_core::session_store::SessionRecord;
use pd_media::bundle::{build_design_bundle_zip, build_estimate_csv, DesignBundleInput};
use pd_media::collage::{build_collage_png, CollageOptions, CollageShot};
use pd_media::floorplan::generate_floorplan_png;
use pd_media::logs_zip::build_logs_zip;
use pd_media::pdf::{build_pdf_bytes, PdfAlbumInput};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;

fn not_found_session(sid: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": format!("Сессия '{sid}' не найдена") })),
    )
        .into_response()
}

fn room_dims(rec: &SessionRecord) -> (String, f64, f64, f64, String, String, String) {
    let layout = if rec.layout_3d.is_object() {
        Some(&rec.layout_3d)
    } else {
        None
    };
    let cfg = &rec.config;
    let room_type = cfg["room_type"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains("Авто"))
        .unwrap_or("Гостиная")
        .to_string();
    let w = layout
        .and_then(|l| l["width_m"].as_f64())
        .or_else(|| cfg["width_m"].as_f64())
        .unwrap_or(3.2);
    let l = layout
        .and_then(|l| l["length_m"].as_f64())
        .or_else(|| cfg["length_m"].as_f64())
        .unwrap_or(4.2);
    let h = layout
        .and_then(|l| l["height_m"].as_f64())
        .or_else(|| cfg["ceiling_h"].as_f64())
        .unwrap_or(2.7);
    let win = layout
        .and_then(|l| l["window_wall"].as_str())
        .or_else(|| cfg["window_wall"].as_str())
        .unwrap_or("Сверху (Север)")
        .to_string();
    let door = layout
        .and_then(|l| l["door_wall"].as_str())
        .or_else(|| cfg["door_wall"].as_str())
        .unwrap_or("Снизу (Юг)")
        .to_string();
    let budget = cfg["budget_tier"]
        .as_str()
        .unwrap_or("Стандарт")
        .to_string();
    (room_type, w, l, h, win, door, budget)
}

fn style_palette(style_name: &str) -> Vec<Value> {
    let styles = styles_response();
    if let Some(arr) = styles["styles"].as_array() {
        if let Some(st) = arr
            .iter()
            .find(|s| s["name"].as_str() == Some(style_name))
            .or_else(|| arr.first())
        {
            if let Some(colors) = st["colors"].as_array() {
                return colors.clone();
            }
        }
    }
    Vec::new()
}

pub async fn api_get_floorplan(
    State(state): State<AppState>,
    Path(sid): Path<String>,
) -> Response {
    let Some(rec) = state.store.get_session(&sid) else {
        return not_found_session(&sid);
    };
    let (room_type, w, l, h, win, door, budget) = room_dims(&rec);
    let layout = if rec.layout_3d.is_object() {
        Some(rec.layout_3d.clone())
    } else {
        None
    };

    let png = tokio::task::spawn_blocking(move || {
        generate_floorplan_png(&room_type, w, l, h, &win, &door, &budget, layout.as_ref())
    })
    .await
    .unwrap_or_default();

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/png")
        .body(axum::body::Body::from(png))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Debug, Deserialize)]
pub struct CreateCollagePayload {
    pub style: Option<String>,
    #[serde(default)]
    pub shot_ids: Vec<String>,
    #[serde(default = "default_auto")]
    pub template: String,
    #[serde(default = "default_light")]
    pub theme: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub include_floorplan: bool,
    #[serde(default = "default_true")]
    pub include_palette: bool,
    #[serde(default = "default_true")]
    pub show_labels: bool,
}

fn default_auto() -> String {
    "auto".to_string()
}
fn default_light() -> String {
    "light".to_string()
}
fn default_true() -> bool {
    true
}

pub async fn api_create_collage(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<CreateCollagePayload>,
) -> Response {
    let Some(rec) = state.store.get_session(&sid) else {
        return not_found_session(&sid);
    };

    // Load matching images from gallery shots or uploaded source photos as fallback.
    let mut shots: Vec<CollageShot> = Vec::new();
    let style_key = req
        .style
        .clone()
        .or_else(|| rec.active_variant_style.clone())
        .unwrap_or_default();

    let gallery_shots: Vec<Value> = if !style_key.is_empty() {
        rec.layout_gallery
            .get(&style_key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    } else {
        rec.layout_gallery
            .values()
            .find_map(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };

    for sh in &gallery_shots {
        if !req.shot_ids.is_empty()
            && !req
                .shot_ids
                .iter()
                .any(|id| sh["id"].as_str() == Some(id.as_str()))
        {
            continue;
        }
        if let Some(url) = sh["image_url"].as_str() {
            let fname = url.split('?').next().unwrap_or(url);
            if let Some(fname) = std::path::Path::new(fname).file_name().and_then(|s| s.to_str()) {
                if let Some(p) = state.store.resolve_media_path(&sid, fname) {
                    if let Ok(im) = image::open(p) {
                        shots.push(CollageShot {
                            label: sh["label"].as_str().unwrap_or("Ракурс").to_string(),
                            image: im,
                        });
                    }
                }
            }
        }
    }

    if shots.is_empty() {
        for m in &rec.source_media {
            if let Some(fname) = m["filename"].as_str() {
                if let Some(p) = state.store.resolve_media_path(&sid, fname) {
                    if let Ok(im) = image::open(p) {
                        shots.push(CollageShot {
                            label: format!("Фото {}", shots.len() + 1),
                            image: im,
                        });
                    }
                }
            }
        }
    }

    if shots.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "Нет изображений в каталоге или загруженных фото для сборки коллажа" })),
        )
            .into_response();
    }

    let (room_type, w, l, h, win, door, budget) = room_dims(&rec);
    let fp_png = if req.include_floorplan {
        let layout = if rec.layout_3d.is_object() {
            Some(&rec.layout_3d)
        } else {
            None
        };
        Some(generate_floorplan_png(&room_type, w, l, h, &win, &door, &budget, layout))
    } else {
        None
    };

    let pal = if req.include_palette {
        style_palette(&style_key)
    } else {
        Vec::new()
    };
    let title = if req.title.trim().is_empty() {
        "ДИЗАЙН-ПРОЕКТ ИНТЕРЬЕРА".to_string()
    } else {
        req.title.trim().to_string()
    };
    let subtitle = format!("{room_type} • {w:.2} × {l:.2} м ({:.2} м²)", w * l);

    let (png_bytes, cw, ch) = build_collage_png(CollageOptions {
        shots: &shots,
        theme: &req.theme,
        title: &title,
        subtitle: &subtitle,
        floorplan_png: fp_png.as_deref(),
        palette: if pal.is_empty() { None } else { Some(&pal) },
        show_labels: req.show_labels,
    });

    let col_id = format!("col_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let fname = format!("layout_collage_{col_id}.png");
    let _ = tokio::fs::write(rec.media_dir.join(&fname), &png_bytes).await;
    let url = format!("/api/media/{sid}/{fname}?v={}", rec.regen_version);

    let col_item = json!({
        "id": col_id,
        "label": if req.title.trim().is_empty() { format!("Коллаж ({} ракурс.)", shots.len()) } else { req.title.trim().to_string() },
        "template": req.template,
        "theme": req.theme,
        "image_url": url,
        "shot_ids": req.shot_ids,
        "ts": chrono::Local::now().format("%H:%M:%S").to_string(),
        "size": [cw, ch],
    });

    let Some(updated) = state.store.add_collage(&sid, col_item.clone()) else {
        return not_found_session(&sid);
    };
    state.journal.record_op(
        Some(&sid),
        "create_collage",
        &format!("Собран коллаж ({} ракурс., {cw}×{ch})", shots.len()),
        "info",
        "backend",
        None,
        None,
    );

    Json(json!({
        "status": "ok",
        "collage": col_item,
        "layout_collages": updated.layout_collages,
        "session": updated.to_client_json(),
    }))
    .into_response()
}

pub async fn api_delete_collage(
    State(state): State<AppState>,
    Path((sid, collage_id)): Path<(String, String)>,
) -> Response {
    match state.store.delete_collage(&sid, &collage_id) {
        Some(updated) => Json(json!({
            "deleted": true,
            "layout_collages": updated.layout_collages,
        }))
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Коллаж не найден" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ExportPdfPayload {
    pub style: Option<String>,
    #[serde(default)]
    pub project_title: String,
    #[serde(default)]
    pub client_note: String,
    #[serde(default)]
    pub room_name_override: String,
    #[serde(default)]
    pub style_override: String,
    #[serde(default)]
    pub designer_name: String,
    #[serde(default = "default_true")]
    pub include_palette: bool,
    #[serde(default = "default_true")]
    pub include_floorplan: bool,
    #[serde(default = "default_true")]
    pub include_estimate: bool,
    pub custom_estimate_rows: Option<Vec<Value>>,
}

pub async fn api_get_pdf(
    State(state): State<AppState>,
    Path(sid): Path<String>,
) -> Response {
    build_pdf_response(&state, &sid, ExportPdfPayload::default()).await
}

pub async fn api_post_pdf(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    Json(req): Json<ExportPdfPayload>,
) -> Response {
    build_pdf_response(&state, &sid, req).await
}

async fn build_pdf_response(state: &AppState, sid: &str, req: ExportPdfPayload) -> Response {
    let Some(rec) = state.store.get_session(sid) else {
        return not_found_session(sid);
    };
    let (mut room_type, w, l, h, win, door, budget) = room_dims(&rec);
    if !req.room_name_override.trim().is_empty() {
        room_type = req.room_name_override.trim().to_string();
    }
    let style_name = if !req.style_override.trim().is_empty() {
        req.style_override.trim().to_string()
    } else {
        req.style
            .or_else(|| rec.active_variant_style.clone())
            .unwrap_or_else(|| "Скандинавский (Scandi)".to_string())
    };
    let palette = style_palette(&style_name);
    let est_rows = req
        .custom_estimate_rows
        .or_else(|| rec.custom_estimate_rows.clone())
        .unwrap_or_else(|| rec.live_estimate_rows.clone());

    let layout = if rec.layout_3d.is_object() {
        Some(rec.layout_3d.clone())
    } else {
        None
    };

    // Load latest collage image from disk if available
    let collage_bytes = rec
        .layout_collages
        .last()
        .and_then(|c| c["image_url"].as_str())
        .and_then(|u| {
            let clean = u.split('?').next().unwrap_or(u);
            std::path::Path::new(clean)
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|fnm| state.store.resolve_media_path(sid, fnm))
        })
        .and_then(|p| std::fs::read(p).ok());

    let pdf_bytes = tokio::task::spawn_blocking(move || {
        let fp_png = if req.include_floorplan {
            Some(generate_floorplan_png(
                &room_type,
                w,
                l,
                h,
                &win,
                &door,
                &budget,
                layout.as_ref(),
            ))
        } else {
            None
        };
        build_pdf_bytes(PdfAlbumInput {
            project_title: &req.project_title,
            room_type: &room_type,
            style_name: &style_name,
            designer_name: &req.designer_name,
            client_note: &req.client_note,
            width_m: w,
            length_m: l,
            height_m: h,
            palette: &palette,
            floorplan_png: fp_png.as_deref(),
            collage_png: collage_bytes.as_deref(),
            estimate_rows: &est_rows,
            include_floorplan: req.include_floorplan,
            include_estimate: req.include_estimate,
            include_palette: req.include_palette,
        })
    })
    .await
    .unwrap_or_default();

    state.journal.record_op(
        Some(sid),
        "export_pdf",
        &format!("Собран PDF-альбом ({} КБ)", pdf_bytes.len() / 1024),
        "info",
        "backend",
        None,
        None,
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/pdf")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"design_project_{sid}.pdf\""),
        )
        .body(axum::body::Body::from(pdf_bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn api_export_logs_zip(
    State(state): State<AppState>,
    Path(sid): Path<String>,
) -> Response {
    let Some(rec) = state.store.get_session(&sid) else {
        return not_found_session(&sid);
    };
    let entries = state.journal.get_ops(Some(&sid), 500, None);
    let logs_dir = state.config.paths.logs_dir.clone();
    match build_logs_zip(&sid, &entries, Some(&rec), &logs_dir) {
        Ok((bytes, fname, saved)) => {
            state.journal.record_op(
                Some(&sid),
                "logs_export",
                &format!("Логи упакованы в {fname}"),
                "info",
                "backend",
                None,
                Some(json!({ "saved_path": saved.display().to_string() })),
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/zip")
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{fname}\""),
                )
                .body(axum::body::Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": format!("Ошибка упаковки логов: {err}") })),
        )
            .into_response(),
    }
}

// ---- HF preset download routes (always native) ----

#[derive(Debug, Deserialize)]
pub struct DownloadPresetPayload {
    pub preset_id: String,
}

pub async fn api_models_download_preset(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<DownloadPresetPayload>,
) -> Response {
    if !is_loopback_ip(peer.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Загрузка весов на ПК доступна только в локальном запуске" })),
        )
            .into_response();
    }
    match state.models.start_preset_download(&req.preset_id) {
        Ok(st) => Json(json!({ "status": "ok", "download_status": st })).into_response(),
        Err((code, msg)) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
            (status, Json(json!({ "detail": msg }))).into_response()
        }
    }
}

pub async fn api_models_download_status(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "download_status": state.models.download_status(),
        "catalog": state.models.public_catalog(),
    }))
}

pub async fn api_models_download_cancel(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "download_status": state.models.cancel_download(),
    }))
}

// ---- Native desktop dialogs (loopback-only) ----

pub async fn api_pick_model_file(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !is_loopback_ip(peer.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Выбор файла доступен только в локальном запуске" })),
        )
            .into_response();
    }
    let init_dir = state.models.resolve_cache_dir();
    let picked = tokio::task::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title("Выберите файл модели (.safetensors / .ckpt)")
            .set_directory(init_dir)
            .add_filter("Model Weights", &["safetensors", "ckpt"])
            .pick_file()
    })
    .await
    .ok()
    .flatten();

    match picked {
        Some(p) => Json(json!({ "cancelled": false, "path": p.display().to_string() })).into_response(),
        None => Json(json!({ "cancelled": true, "path": "" })).into_response(),
    }
}

pub async fn api_pick_folder(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !is_loopback_ip(peer.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Диалог выбора папки доступен только в локальном запуске" })),
        )
            .into_response();
    }
    let init_dir = state.config.paths.default_export_root.clone();
    let _ = std::fs::create_dir_all(&init_dir);
    let picked = tokio::task::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title("Выберите папку для сохранения")
            .set_directory(init_dir)
            .pick_folder()
    })
    .await
    .ok()
    .flatten();

    match picked {
        Some(p) => Json(json!({ "cancelled": false, "path": p.display().to_string() })).into_response(),
        None => Json(json!({ "cancelled": true, "path": "" })).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct OpenFolderPayload {
    pub path: Option<String>,
}

pub async fn api_open_folder(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Option<Json<OpenFolderPayload>>,
) -> Response {
    if !is_loopback_ip(peer.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Открытие проводника доступно только локально" })),
        )
            .into_response();
    }
    let requested = body
        .and_then(|Json(b)| b.path)
        .unwrap_or_default();
    let target = if !requested.trim().is_empty() && std::path::Path::new(requested.trim()).exists() {
        std::path::PathBuf::from(requested.trim())
    } else {
        let d = state.config.paths.default_export_root.clone();
        let _ = std::fs::create_dir_all(&d);
        d
    };
    let folder = if target.is_dir() {
        target
    } else {
        target.parent().map(std::path::Path::to_path_buf).unwrap_or(target)
    };

    #[cfg(windows)]
    let res = std::process::Command::new("explorer.exe").arg(&folder).spawn();
    #[cfg(not(windows))]
    let res = std::process::Command::new("xdg-open").arg(&folder).spawn();

    match res {
        Ok(_) => Json(json!({ "opened": true, "path": folder.display().to_string() })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": format!("Не удалось открыть папку: {err}") })),
        )
            .into_response(),
    }
}

// ---- Final Stage 3/4 CPU routes: download-design, export-to-disk, undo ----

#[derive(Debug, Default, Deserialize)]
pub struct DownloadDesignQuery {
    pub style: Option<String>,
}

fn assemble_design_bundle(state: &AppState, sid: &str, style_opt: Option<String>) -> Option<(Vec<u8>, String)> {
    let rec = state.store.get_session(sid)?;
    let (room_type, w, l, h, win, door, budget) = room_dims(&rec);
    let style_name = style_opt
        .or_else(|| rec.active_variant_style.clone())
        .unwrap_or_else(|| "Скандинавский (Scandi)".to_string());
    let palette = style_palette(&style_name);
    let est_rows = rec
        .custom_estimate_rows
        .clone()
        .unwrap_or_else(|| rec.live_estimate_rows.clone());
    let layout = if rec.layout_3d.is_object() {
        Some(&rec.layout_3d)
    } else {
        None
    };

    let fp_png = generate_floorplan_png(&room_type, w, l, h, &win, &door, &budget, layout);
    let mut collages: Vec<(String, Vec<u8>)> = Vec::new();
    for c in &rec.layout_collages {
        if let Some(u) = c["image_url"].as_str() {
            let clean = u.split('?').next().unwrap_or(u);
            if let Some(fnm) = std::path::Path::new(clean).file_name().and_then(|s| s.to_str()) {
                if let Some(p) = state.store.resolve_media_path(sid, fnm) {
                    if let Ok(bytes) = std::fs::read(p) {
                        collages.push((fnm.to_string(), bytes));
                    }
                }
            }
        }
    }
    let pdf_bytes = build_pdf_bytes(PdfAlbumInput {
        project_title: "",
        room_type: &room_type,
        style_name: &style_name,
        designer_name: "",
        client_note: "",
        width_m: w,
        length_m: l,
        height_m: h,
        palette: &palette,
        floorplan_png: Some(&fp_png),
        collage_png: collages.last().map(|(_, b)| b.as_slice()),
        estimate_rows: &est_rows,
        include_floorplan: true,
        include_estimate: true,
        include_palette: true,
    });

    let zip_bytes = build_design_bundle_zip(DesignBundleInput {
        style_name: &style_name,
        floorplan_png: &fp_png,
        pdf_bytes: &pdf_bytes,
        estimate_rows: &est_rows,
        collages: &collages,
        gallery_images: &[],
    })
    .ok()?;
    Some((zip_bytes, style_name))
}

pub async fn api_download_design(
    State(state): State<AppState>,
    Path(sid): Path<String>,
    axum::extract::Query(q): axum::extract::Query<DownloadDesignQuery>,
) -> Response {
    let st_clone = state.clone();
    let sid_clone = sid.clone();
    let built = tokio::task::spawn_blocking(move || assemble_design_bundle(&st_clone, &sid_clone, q.style))
        .await
        .ok()
        .flatten();

    let Some((bytes, _style)) = built else {
        return not_found_session(&sid);
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"design_{sid}.zip\""),
        )
        .body(axum::body::Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Debug, Default, Deserialize)]
pub struct ExportToDiskPayload {
    #[serde(default = "default_pdf_kind")]
    pub kind: String,
    #[serde(default)]
    pub target_dir: String,
    pub style: Option<String>,
    pub collage_id: Option<String>,
    pub media_url: Option<String>,
}

fn default_pdf_kind() -> String {
    "pdf".to_string()
}

pub async fn api_export_to_disk(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(sid): Path<String>,
    Json(req): Json<ExportToDiskPayload>,
) -> Response {
    let Some(rec) = state.store.get_session(&sid) else {
        return not_found_session(&sid);
    };

    let default_root = state.config.paths.default_export_root.clone();
    let _ = std::fs::create_dir_all(&default_root);
    let target_dir = if req.target_dir.trim().is_empty() {
        default_root.clone()
    } else {
        let cand = std::path::PathBuf::from(req.target_dir.trim());
        let def_canon = std::fs::canonicalize(&default_root).unwrap_or_else(|_| default_root.clone());
        let cand_canon = std::fs::canonicalize(&cand).unwrap_or_else(|_| cand.clone());
        let in_default = cand_canon == def_canon || cand_canon.starts_with(&def_canon);
        if !in_default && !is_loopback_ip(peer.ip()) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "detail": "Сохранение в произвольную папку доступно только в локальном запуске" })),
            )
                .into_response();
        }
        cand
    };
    if let Err(err) = std::fs::create_dir_all(&target_dir) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": format!("Нет доступа к папке: {err}") })),
        )
            .into_response();
    }

    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let kind = req.kind.trim().to_ascii_lowercase();
    let (fname, payload): (String, Vec<u8>) = match kind.as_str() {
        "csv" => {
            let rows = rec
                .custom_estimate_rows
                .clone()
                .unwrap_or_else(|| rec.live_estimate_rows.clone());
            (format!("estimate_{sid}_{ts}.csv"), build_estimate_csv(&rows))
        }
        "pdf" => {
            let (room_type, w, l, h, win, door, budget) = room_dims(&rec);
            let st_name = req
                .style
                .or_else(|| rec.active_variant_style.clone())
                .unwrap_or_else(|| "Скандинавский (Scandi)".to_string());
            let palette = style_palette(&st_name);
            let est_rows = rec
                .custom_estimate_rows
                .clone()
                .unwrap_or_else(|| rec.live_estimate_rows.clone());
            let layout = if rec.layout_3d.is_object() {
                Some(&rec.layout_3d)
            } else {
                None
            };
            let fp = generate_floorplan_png(&room_type, w, l, h, &win, &door, &budget, layout);
            let pdf = build_pdf_bytes(PdfAlbumInput {
                project_title: "",
                room_type: &room_type,
                style_name: &st_name,
                designer_name: "",
                client_note: "",
                width_m: w,
                length_m: l,
                height_m: h,
                palette: &palette,
                floorplan_png: Some(&fp),
                collage_png: None,
                estimate_rows: &est_rows,
                include_floorplan: true,
                include_estimate: true,
                include_palette: true,
            });
            (format!("design_project_{sid}_{ts}.pdf"), pdf)
        }
        "zip" => {
            let Some((bytes, _)) = assemble_design_bundle(&state, &sid, req.style) else {
                return not_found_session(&sid);
            };
            (format!("design_bundle_{sid}_{ts}.zip"), bytes)
        }
        "collage" => {
            let col = req
                .collage_id
                .as_deref()
                .and_then(|cid| rec.layout_collages.iter().find(|c| c["id"].as_str() == Some(cid)))
                .or_else(|| rec.layout_collages.last());
            let Some(u) = col.and_then(|c| c["image_url"].as_str()) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "detail": "Сначала соберите коллаж" })),
                )
                    .into_response();
            };
            let clean = u.split('?').next().unwrap_or(u);
            let Some(fnm) = std::path::Path::new(clean).file_name().and_then(|s| s.to_str()) else {
                return (StatusCode::NOT_FOUND, Json(json!({ "detail": "Файл коллажа не найден" }))).into_response();
            };
            let Some(p) = state.store.resolve_media_path(&sid, fnm) else {
                return (StatusCode::NOT_FOUND, Json(json!({ "detail": "Файл коллажа не найден" }))).into_response();
            };
            let Ok(bytes) = std::fs::read(p) else {
                return (StatusCode::NOT_FOUND, Json(json!({ "detail": "Не удалось прочитать коллаж" }))).into_response();
            };
            (format!("collage_{sid}_{ts}.png"), bytes)
        }
        "image" => {
            let src = req.media_url.unwrap_or_default();
            let clean = src.split('?').next().unwrap_or(&src);
            let Some(fnm) = std::path::Path::new(clean).file_name().and_then(|s| s.to_str()) else {
                return (StatusCode::NOT_FOUND, Json(json!({ "detail": "Файл изображения не найден" }))).into_response();
            };
            let Some(p) = state.store.resolve_media_path(&sid, fnm) else {
                return (StatusCode::NOT_FOUND, Json(json!({ "detail": "Файл изображения не найден" }))).into_response();
            };
            let Ok(bytes) = std::fs::read(p) else {
                return (StatusCode::NOT_FOUND, Json(json!({ "detail": "Файл изображения не найден" }))).into_response();
            };
            (format!("image_{sid}_{ts}.png"), bytes)
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": format!("Неподдерживаемый тип экспорта: {kind}") })),
            )
                .into_response();
        }
    };

    let out_path = target_dir.join(&fname);
    if let Err(err) = tokio::fs::write(&out_path, &payload).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": format!("Ошибка записи на диск: {err}") })),
        )
            .into_response();
    }
    state.journal.record_op(
        Some(&sid),
        "export_to_disk",
        &format!("Сохранено на диск: {fname}"),
        "info",
        "backend",
        None,
        Some(json!({ "path": out_path.display().to_string(), "kind": kind })),
    );
    Json(json!({
        "saved": true,
        "path": out_path.display().to_string(),
        "filename": fname,
        "dir": target_dir.display().to_string(),
        "size_bytes": payload.len(),
    }))
    .into_response()
}

pub async fn api_undo(State(state): State<AppState>, Path(sid): Path<String>) -> Response {
    match state.store.pop_undo(&sid) {
        Ok(res) => Json(res).into_response(),
        Err("empty") => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "История изменений пуста" })),
        )
            .into_response(),
        Err(_) => not_found_session(&sid),
    }
}
