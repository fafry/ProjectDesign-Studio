//! Thread-safe in-memory session store backed by `runtime_media/{sid}/` directories.
//! Matches `ProjectDesign App/backend/session_store.py` and `_serialize_session` in `main.py`.

use crate::catalog::DEFAULT_ROOM_TYPE;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    #[serde(default = "default_room_type")]
    pub room_type: String,
    #[serde(default = "default_width")]
    pub width_m: f64,
    #[serde(default = "default_length")]
    pub length_m: f64,
    #[serde(default = "default_ceiling")]
    pub ceiling_h: f64,
    #[serde(default)]
    pub auto_dims: bool,
    #[serde(default = "default_budget")]
    pub budget_tier: String,
    #[serde(default = "default_light")]
    pub light_type: String,
    #[serde(default = "default_auto_wall")]
    pub window_wall: String,
    #[serde(default = "default_auto_wall")]
    pub door_wall: String,
    #[serde(default = "default_seed")]
    pub seed: u32,
}

impl Default for CreateSessionRequest {
    fn default() -> Self {
        Self {
            room_type: default_room_type(),
            width_m: default_width(),
            length_m: default_length(),
            ceiling_h: default_ceiling(),
            auto_dims: false,
            budget_tier: default_budget(),
            light_type: default_light(),
            window_wall: default_auto_wall(),
            door_wall: default_auto_wall(),
            seed: default_seed(),
        }
    }
}

fn default_room_type() -> String {
    DEFAULT_ROOM_TYPE.to_string()
}
fn default_width() -> f64 {
    3.2
}
fn default_length() -> f64 {
    4.2
}
fn default_ceiling() -> f64 {
    2.7
}
fn default_budget() -> String {
    "Стандарт (цена/качество)".to_string()
}
fn default_light() -> String {
    "Умеренное освещение".to_string()
}
fn default_auto_wall() -> String {
    "✨ Авто (по съёмке)".to_string()
}
fn default_seed() -> u32 {
    42
}

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub session_id: String,
    pub created_at: f64,
    pub media_dir: PathBuf,
    pub config: Value,
    pub source_media: Vec<Value>,
    pub cv_summary: Value,
    pub plan: Value,
    pub variants: serde_json::Map<String, Value>,
    pub layout_variants: serde_json::Map<String, Value>,
    pub layout_gallery: serde_json::Map<String, Value>,
    pub layout_gallery_ref: serde_json::Map<String, Value>,
    pub layout_3d: Value,
    pub layout_3d_user_edited: bool,
    pub catalogs: Vec<Value>,
    pub active_catalog_id: Option<String>,
    pub live_estimate_rows: Vec<Value>,
    pub custom_estimate_rows: Option<Vec<Value>>,
    pub pdf_options: serde_json::Map<String, Value>,
    pub layout_collages: Vec<Value>,
    pub active_variant_style: Option<String>,
    pub active_3d_source: String,
    pub panorama_360_url: Option<String>,
    pub saved_project_id: Option<String>,
    pub saved_project_title: Option<String>,
    pub last_saved_at: Option<String>,
    pub regen_version: u64,
    pub job_progress: Value,
    pub undo_stack: Vec<Value>,
}

impl SessionRecord {
    pub fn to_client_json(&self) -> Value {
        let has_photo_3d = !self.variants.is_empty();
        let has_layout_3d = !self.layout_variants.is_empty();
        let multi_view_3d_ready = self.source_media.len() >= 2;
        json!({
            "session_id": self.session_id,
            "config": self.config,
            "source_media": self.source_media,
            "multi_view_3d_ready": multi_view_3d_ready,
            "cv_summary": self.cv_summary,
            "plan": self.plan,
            "variants": self.variants,
            "layout_variants": self.layout_variants,
            "layout_gallery": self.layout_gallery,
            "layout_3d": self.layout_3d,
            "catalogs": self.catalogs,
            "active_catalog_id": self.active_catalog_id,
            "live_estimate_rows": self.live_estimate_rows,
            "custom_estimate_active": self.custom_estimate_rows.is_some(),
            "custom_estimate_rows": self.custom_estimate_rows,
            "pdf_options": self.pdf_options,
            "layout_collages": self.layout_collages,
            "has_photo_3d": has_photo_3d,
            "has_layout_3d": has_layout_3d,
            "active_variant_style": self.active_variant_style,
            "active_3d_source": self.active_3d_source,
            "panorama_360_url": self.panorama_360_url,
            "saved_project_id": self.saved_project_id,
            "saved_project_title": self.saved_project_title,
            "last_saved_at": self.last_saved_at,
            "regen_version": self.regen_version,
        })
    }
}

#[derive(Clone)]
pub struct SessionStore {
    media_root: PathBuf,
    sessions: Arc<Mutex<HashMap<String, SessionRecord>>>,
}

impl SessionStore {
    pub fn new(media_root: PathBuf, projects_root: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&media_root);
        let _ = std::fs::create_dir_all(&projects_root);
        Self {
            media_root,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn media_root(&self) -> &Path {
        &self.media_root
    }

    pub fn create_session(&self, req: CreateSessionRequest) -> SessionRecord {
        let sid: String = Uuid::new_v4().simple().to_string().chars().take(12).collect();
        let media_dir = self.media_root.join(&sid);
        let _ = std::fs::create_dir_all(&media_dir);

        let mut cfg = serde_json::to_value(&req).unwrap_or_else(|_| json!({}));
        if let Some(obj) = cfg.as_object_mut() {
            obj.entry("auto_dims").or_insert(Value::Bool(false));
            obj.entry("dims_ready").or_insert(Value::Bool(true));
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        let record = SessionRecord {
            session_id: sid.clone(),
            created_at: now,
            media_dir,
            config: cfg,
            source_media: Vec::new(),
            cv_summary: Value::Null,
            plan: Value::Null,
            variants: serde_json::Map::new(),
            layout_variants: serde_json::Map::new(),
            layout_gallery: serde_json::Map::new(),
            layout_gallery_ref: serde_json::Map::new(),
            layout_3d: Value::Null,
            layout_3d_user_edited: false,
            catalogs: Vec::new(),
            active_catalog_id: None,
            live_estimate_rows: Vec::new(),
            custom_estimate_rows: None,
            pdf_options: serde_json::Map::new(),
            layout_collages: Vec::new(),
            active_variant_style: None,
            active_3d_source: "photo".to_string(),
            panorama_360_url: None,
            saved_project_id: None,
            saved_project_title: None,
            last_saved_at: None,
            regen_version: 1,
            job_progress: default_progress_json(),
            undo_stack: Vec::new(),
        };

        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(sid, record.clone());
        record
    }

    pub fn get_session(&self, sid: &str) -> Option<SessionRecord> {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(sid).cloned()
    }

    pub fn get_progress(&self, sid: &str) -> Option<Value> {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get(sid)?;
        let mut prog = rec.job_progress.clone();
        if let Some(obj) = prog.as_object_mut() {
            obj.entry("warm_sdxl").or_insert(Value::Bool(false));
            obj.entry("warm_sdxl_turbo").or_insert(Value::Bool(false));
            obj.entry("warm_sd15").or_insert(Value::Bool(false));
            obj.entry("gpu_free_gb").or_insert(Value::Null);
            obj.entry("gpu_total_gb").or_insert(Value::Null);
        }
        Some(prog)
    }

    /// Safely resolves a file inside `runtime_media/{sid}/` blocking directory traversal.
    pub fn resolve_media_path(&self, sid: &str, filename: &str) -> Option<PathBuf> {
        if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
            return None;
        }
        let rec = self.get_session(sid)?;
        let base_dir = std::fs::canonicalize(&rec.media_dir).ok()?;
        let candidate = base_dir.join(filename);
        let canonical = std::fs::canonicalize(&candidate).ok()?;
        if !canonical.starts_with(&base_dir) || !canonical.is_file() {
            return None;
        }
        Some(canonical)
    }

    pub fn set_active_variant(&self, sid: &str, style: &str) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        rec.active_variant_style = Some(style.to_string());
        Some(rec.clone())
    }

    pub fn get_or_init_layout_3d(&self, sid: &str, reset: bool) -> Option<Value> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        if reset || rec.layout_3d.is_null() {
            rec.layout_3d = crate::layout::build_initial_layout_3d(&rec.config);
            rec.layout_3d_user_edited = false;
        }
        Some(rec.layout_3d.clone())
    }

    pub fn set_layout_3d(&self, sid: &str, layout: Value) -> Option<Value> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        rec.layout_3d = layout.clone();
        rec.layout_3d_user_edited = true;
        Some(layout)
    }

    pub fn update_pdf_options(&self, sid: &str, opts: serde_json::Map<String, Value>) -> Option<serde_json::Map<String, Value>> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        rec.pdf_options = opts.clone();
        Some(opts)
    }

    pub fn update_estimate(&self, sid: &str, rows: Vec<Value>, reset_to_auto: bool) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        if reset_to_auto {
            rec.custom_estimate_rows = None;
        } else {
            rec.live_estimate_rows = rows.clone();
            rec.custom_estimate_rows = Some(rows);
        }
        Some(rec.clone())
    }

    pub fn mark_saved_project(&self, sid: &str, project_id: &str, title: &str, saved_at: &str) {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = guard.get_mut(sid) {
            rec.saved_project_id = Some(project_id.to_string());
            rec.saved_project_title = Some(title.to_string());
            rec.last_saved_at = Some(saved_at.to_string());
        }
    }

    pub fn hydrate_from_project(&self, sid: &str, meta: &Value) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        if let Some(v) = meta.get("config").filter(|v| v.is_object()) {
            rec.config = v.clone();
        }
        if let Some(arr) = meta.get("source_media").and_then(Value::as_array) {
            rec.source_media = arr.clone();
        }
        if let Some(v) = meta.get("cv_summary") {
            rec.cv_summary = v.clone();
        }
        if let Some(v) = meta.get("plan") {
            rec.plan = v.clone();
        }
        if let Some(m) = meta.get("variants").and_then(Value::as_object) {
            rec.variants = m.clone();
        }
        if let Some(m) = meta.get("layout_variants").and_then(Value::as_object) {
            rec.layout_variants = m.clone();
        }
        if let Some(m) = meta.get("layout_gallery").and_then(Value::as_object) {
            rec.layout_gallery = m.clone();
        }
        if let Some(arr) = meta.get("catalogs").and_then(Value::as_array) {
            rec.catalogs = arr.clone();
        }
        rec.active_catalog_id = meta.get("active_catalog_id").and_then(Value::as_str).map(str::to_string);
        if let Some(arr) = meta.get("custom_estimate_rows").and_then(Value::as_array) {
            rec.custom_estimate_rows = Some(arr.clone());
            rec.live_estimate_rows = arr.clone();
        }
        if let Some(m) = meta.get("pdf_options").and_then(Value::as_object) {
            rec.pdf_options = m.clone();
        }
        if let Some(arr) = meta.get("layout_collages").and_then(Value::as_array) {
            rec.layout_collages = arr.clone();
        }
        if let Some(l) = meta.get("layout_3d") {
            rec.layout_3d = l.clone();
        }
        rec.active_variant_style = meta.get("active_variant_style").and_then(Value::as_str).map(str::to_string);
        if let Some(s) = meta.get("active_3d_source").and_then(Value::as_str) {
            rec.active_3d_source = s.to_string();
        }
        rec.panorama_360_url = meta.get("panorama_360_url").and_then(Value::as_str).map(str::to_string);
        rec.saved_project_id = meta.get("project_id").and_then(Value::as_str).map(str::to_string);
        rec.saved_project_title = meta.get("title").and_then(Value::as_str).map(str::to_string);
        rec.last_saved_at = meta.get("updated_at").and_then(Value::as_str).map(str::to_string);
        Some(rec.clone())
    }

    pub fn create_catalog(&self, sid: &str, name: &str, style: &str) -> Option<(Value, SessionRecord)> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let clean_name = {
            let t = name.trim();
            if t.is_empty() {
                format!("Каталог {}", rec.catalogs.len() + 1)
            } else {
                t.chars().take(80).collect()
            }
        };
        let base_style = {
            let t = style.trim();
            if t.is_empty() {
                clean_name.clone()
            } else {
                t.to_string()
            }
        };
        let mut style_key = base_style.clone();
        let mut suffix = 2usize;
        while rec.layout_gallery.contains_key(&style_key) {
            style_key = format!("{base_style} ({suffix})");
            suffix += 1;
        }
        let cid = format!("cat_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let cat = json!({
            "id": cid,
            "name": clean_name,
            "style": style_key,
            "reference_shot_id": Value::Null,
            "shot_count": 0,
        });
        rec.layout_gallery.insert(style_key, json!([]));
        rec.catalogs.push(cat.clone());
        rec.active_catalog_id = Some(cid);
        Some((cat, rec.clone()))
    }

    pub fn rename_catalog(&self, sid: &str, catalog_id: &str, new_name: &str) -> Option<(Value, SessionRecord)> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let cat = rec
            .catalogs
            .iter_mut()
            .find(|c| c["id"].as_str() == Some(catalog_id))?;
        let trimmed: String = new_name.trim().chars().take(80).collect();
        cat["name"] = Value::String(trimmed);
        let cloned = cat.clone();
        Some((cloned, rec.clone()))
    }

    pub fn delete_catalog(&self, sid: &str, catalog_id: &str) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let pos = rec
            .catalogs
            .iter()
            .position(|c| c["id"].as_str() == Some(catalog_id))?;
        let removed = rec.catalogs.remove(pos);
        if let Some(st_k) = removed["style"].as_str() {
            rec.layout_gallery.remove(st_k);
            rec.layout_gallery_ref.remove(st_k);
        }
        if rec.active_catalog_id.as_deref() == Some(catalog_id) {
            rec.active_catalog_id = rec
                .catalogs
                .first()
                .and_then(|c| c["id"].as_str())
                .map(str::to_string);
        }
        Some(rec.clone())
    }

    pub fn update_gallery_shot(
        &self,
        sid: &str,
        shot_id: &str,
        style: Option<&str>,
        label: Option<&str>,
        note: Option<&str>,
        include_in_pdf: Option<bool>,
    ) -> Option<(String, Value)> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let keys: Vec<String> = match style {
            Some(s) if rec.layout_gallery.contains_key(s) => vec![s.to_string()],
            _ => rec.layout_gallery.keys().cloned().collect(),
        };
        for st_k in keys {
            if let Some(arr) = rec.layout_gallery.get_mut(&st_k).and_then(Value::as_array_mut) {
                if let Some(sh) = arr.iter_mut().find(|s| s["id"].as_str() == Some(shot_id)) {
                    if let Some(l) = label {
                        let t = l.trim();
                        if !t.is_empty() {
                            sh["label"] = Value::String(t.to_string());
                        }
                    }
                    if let Some(n) = note {
                        sh["note"] = Value::String(n.trim().to_string());
                    }
                    if let Some(inc) = include_in_pdf {
                        sh["include_in_pdf"] = Value::Bool(inc);
                    }
                    return Some((st_k, Value::Object(rec.layout_gallery.clone())));
                }
            }
        }
        None
    }

    pub fn delete_gallery_shot(&self, sid: &str, shot_id: &str, style: Option<&str>) -> Option<Value> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let keys: Vec<String> = match style {
            Some(s) if rec.layout_gallery.contains_key(s) => vec![s.to_string()],
            _ => rec.layout_gallery.keys().cloned().collect(),
        };
        let mut removed = false;
        for st_k in keys {
            if let Some(arr) = rec.layout_gallery.get_mut(&st_k).and_then(Value::as_array_mut) {
                let before = arr.len();
                arr.retain(|s| s["id"].as_str() != Some(shot_id));
                if arr.len() < before {
                    removed = true;
                    if rec.layout_gallery_ref.get(&st_k).and_then(Value::as_str) == Some(shot_id) {
                        if let Some(first_id) = arr.first().and_then(|s| s["id"].as_str()) {
                            rec.layout_gallery_ref.insert(st_k.clone(), Value::String(first_id.to_string()));
                        } else {
                            rec.layout_gallery_ref.remove(&st_k);
                        }
                    }
                }
            }
        }
        if removed {
            Some(Value::Object(rec.layout_gallery.clone()))
        } else {
            None
        }
    }

    pub fn clear_gallery(&self, sid: &str, style: Option<&str>) -> Option<Value> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        if let Some(st_k) = style {
            rec.layout_gallery.remove(st_k);
            rec.layout_gallery_ref.remove(st_k);
        } else {
            rec.layout_gallery.clear();
            rec.layout_gallery_ref.clear();
        }
        Some(Value::Object(rec.layout_gallery.clone()))
    }

    pub fn set_gallery_reference(&self, sid: &str, shot_id: &str, style: Option<&str>) -> Option<(String, Value)> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let keys: Vec<String> = match style {
            Some(s) if rec.layout_gallery.contains_key(s) => vec![s.to_string()],
            _ => rec.layout_gallery.keys().cloned().collect(),
        };
        for st_k in keys {
            if let Some(arr) = rec.layout_gallery.get(&st_k).and_then(Value::as_array) {
                if arr.iter().any(|s| s["id"].as_str() == Some(shot_id)) {
                    rec.layout_gallery_ref
                        .insert(st_k.clone(), Value::String(shot_id.to_string()));
                    return Some((st_k, Value::Object(rec.layout_gallery.clone())));
                }
            }
        }
        None
    }

    pub fn reorder_gallery(&self, sid: &str, style: Option<&str>, shot_ids: &[String]) -> Option<(String, Value)> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let st_k = style
            .filter(|s| rec.layout_gallery.contains_key(*s))
            .map(str::to_string)
            .or_else(|| {
                rec.active_variant_style
                    .clone()
                    .filter(|s| rec.layout_gallery.contains_key(s))
            })
            .or_else(|| rec.layout_gallery.keys().next().cloned())?;

        let arr = rec.layout_gallery.get_mut(&st_k)?.as_array_mut()?;
        let mut reordered = Vec::with_capacity(arr.len());
        let mut used = vec![false; arr.len()];
        for wanted in shot_ids {
            if let Some(pos) = arr
                .iter()
                .position(|s| s["id"].as_str() == Some(wanted.as_str()))
            {
                if !used[pos] {
                    used[pos] = true;
                    reordered.push(arr[pos].clone());
                }
            }
        }
        for (i, item) in arr.iter().enumerate() {
            if !used[i] {
                reordered.push(item.clone());
            }
        }
        *arr = reordered;
        Some((st_k, Value::Object(rec.layout_gallery.clone())))
    }

    pub fn replace_uploaded_photos(&self, sid: &str, files: &[(String, Vec<u8>)]) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let mut media_list = Vec::new();
        for (idx, (ext, bytes)) in files.iter().enumerate() {
            let safe_ext = match ext.to_ascii_lowercase().as_str() {
                "jpg" | "jpeg" => "jpg",
                "webp" => "webp",
                _ => "png",
            };
            let fname = format!("source_photo_{idx}.{safe_ext}");
            let out_path = rec.media_dir.join(&fname);
            let _ = std::fs::write(&out_path, bytes);
            media_list.push(json!({
                "idx": idx,
                "url": format!("/api/media/{sid}/{fname}?v={}", rec.regen_version),
                "filename": fname,
                "source_type": "photo",
                "width": Value::Null,
                "height": Value::Null,
                "sharpness": Value::Null,
                "angle_hint": Value::Null,
            }));
        }
        rec.source_media = media_list;
        if let Some(obj) = rec.config.as_object_mut() {
            obj.insert("dims_ready".to_string(), Value::Bool(false));
        }
        Some(rec.clone())
    }

    pub fn add_collage(&self, sid: &str, col_item: Value) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        rec.regen_version += 1;
        rec.layout_collages.push(col_item);
        if rec.layout_collages.len() > 12 {
            let drop_n = rec.layout_collages.len() - 12;
            rec.layout_collages.drain(0..drop_n);
        }
        Some(rec.clone())
    }

    pub fn delete_collage(&self, sid: &str, collage_id: &str) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid)?;
        let before = rec.layout_collages.len();
        rec.layout_collages
            .retain(|c| c["id"].as_str() != Some(collage_id));
        if rec.layout_collages.len() == before {
            return None;
        }
        Some(rec.clone())
    }

    pub fn pop_undo(&self, sid: &str) -> Result<Value, &'static str> {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard.get_mut(sid).ok_or("not_found")?;
        let Some(snap) = rec.undo_stack.pop() else {
            return Err("empty");
        };
        rec.regen_version += 1;
        Ok(json!({
            "regen_version": rec.regen_version,
            "undo_count": rec.undo_stack.len(),
            "snapshot": snap,
        }))
    }
}

pub fn default_progress_json() -> Value {
    json!({
        "active": false,
        "phase": "",
        "done": 0,
        "total": 0,
        "percent": 0,
        "eta_min_s": 0,
        "eta_max_s": 0,
        "warm_model": false,
        "started_at": 0.0,
        "updated_at": 0.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_get_and_media_traversal_protection() {
        let base = std::env::temp_dir().join(format!("pd_sess_test_{}", Uuid::new_v4()));
        let store = SessionStore::new(base.join("runtime_media"), base.join("saved_projects"));
        let rec = store.create_session(CreateSessionRequest::default());
        assert_eq!(rec.session_id.len(), 12);
        assert!(store.get_session(&rec.session_id).is_some());

        let js = rec.to_client_json();
        assert_eq!(js["session_id"], rec.session_id);
        assert_eq!(js["config"]["dims_ready"], true);
        assert_eq!(js["active_3d_source"], "photo");
        assert_eq!(js["custom_estimate_active"], false);

        let file_path = rec.media_dir.join("ok.png");
        std::fs::write(&file_path, b"png").unwrap();
        assert!(store.resolve_media_path(&rec.session_id, "ok.png").is_some());
        assert!(store.resolve_media_path(&rec.session_id, "../secret.txt").is_none());
        assert!(store.resolve_media_path(&rec.session_id, "sub\\ok.png").is_none());
        assert!(store.resolve_media_path("missing", "ok.png").is_none());

        let _ = std::fs::remove_dir_all(&base);
    }
}
