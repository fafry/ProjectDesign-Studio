//! Disk persistence for saved projects (`saved_projects/{project_id}/`).
//! Compatible with v2.2.0 `project.json` layout and media copying.

use crate::session_store::{CreateSessionRequest, SessionRecord, SessionStore};
use chrono::Local;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub fn is_valid_project_id(pid: &str) -> bool {
    let len = pid.len();
    (3..=80).contains(&len)
        && pid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn resolve_project_dir(projects_root: &Path, project_id: &str) -> Option<PathBuf> {
    let pid = project_id.trim();
    if !is_valid_project_id(pid) {
        return None;
    }
    let _ = std::fs::create_dir_all(projects_root);
    let root_canon = std::fs::canonicalize(projects_root).ok()?;
    let target = projects_root.join(pid);
    if target.exists() {
        let target_canon = std::fs::canonicalize(&target).ok()?;
        if !target_canon.starts_with(&root_canon) {
            return None;
        }
        Some(target_canon)
    } else {
        Some(target)
    }
}

pub fn list_saved_projects(projects_root: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(projects_root) else {
        return Vec::new();
    };
    let mut items: Vec<(String, Value)> = Vec::new();
    for ent in entries.flatten() {
        let dir = ent.path();
        if !dir.is_dir() {
            continue;
        }
        let pid = ent.file_name().to_string_lossy().to_string();
        if !is_valid_project_id(&pid) {
            continue;
        }
        let meta_path = dir.join("project.json");
        if !meta_path.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let updated_at = meta["updated_at"]
            .as_str()
            .or_else(|| meta["saved_at"].as_str())
            .unwrap_or("")
            .to_string();
        items.push((
            updated_at.clone(),
            json!({
                "project_id": meta["project_id"].as_str().unwrap_or(&pid),
                "title": meta["title"].as_str().unwrap_or("Проект"),
                "updated_at": updated_at,
                "room_type": meta["config"]["room_type"].as_str().unwrap_or(""),
                "active_variant_style": meta["active_variant_style"],
                "source_media_count": meta["source_media"].as_array().map_or(0, Vec::len),
                "has_layout_3d": !meta["layout_3d"].is_null(),
            }),
        ));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items.into_iter().map(|(_, v)| v).collect()
}

pub fn save_project_to_disk(
    rec: &SessionRecord,
    title: &str,
    projects_root: &Path,
) -> Result<Value, String> {
    let pid = rec
        .saved_project_id
        .clone()
        .filter(|id| is_valid_project_id(id))
        .unwrap_or_else(|| {
            let stamp = Local::now().format("%Y%m%d_%H%M%S");
            let short = &Uuid::new_v4().simple().to_string()[..6];
            format!("proj_{stamp}_{short}")
        });

    let proj_dir = resolve_project_dir(projects_root, &pid)
        .ok_or_else(|| "Некорректный идентификатор проекта".to_string())?;
    let media_dst = proj_dir.join("media");
    std::fs::create_dir_all(&media_dst).map_err(|e| e.to_string())?;

    // Copy runtime_media files into saved_projects/{pid}/media/
    if let Ok(entries) = std::fs::read_dir(&rec.media_dir) {
        for ent in entries.flatten() {
            let p = ent.path();
            if p.is_file() {
                if let Some(name) = p.file_name() {
                    let _ = std::fs::copy(&p, media_dst.join(name));
                }
            }
        }
    }

    let clean_title = {
        let t = title.trim();
        if !t.is_empty() {
            t.chars().take(120).collect::<String>()
        } else if let Some(existing) = rec.saved_project_title.as_deref().filter(|s| !s.is_empty())
        {
            existing.to_string()
        } else {
            format!("Проект {}", Local::now().format("%d.%m %H:%M"))
        }
    };
    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let payload = json!({
        "project_id": pid,
        "title": clean_title,
        "updated_at": now_str,
        "config": rec.config,
        "source_media": rec.source_media,
        "cv_summary": rec.cv_summary,
        "plan": rec.plan,
        "variants": rec.variants,
        "layout_variants": rec.layout_variants,
        "layout_gallery": rec.layout_gallery,
        "catalogs": rec.catalogs,
        "active_catalog_id": rec.active_catalog_id,
        "custom_estimate_rows": rec.custom_estimate_rows,
        "pdf_options": rec.pdf_options,
        "layout_collages": rec.layout_collages,
        "layout_3d": rec.layout_3d,
        "active_variant_style": rec.active_variant_style,
        "active_3d_source": rec.active_3d_source,
        "panorama_360_url": rec.panorama_360_url,
    });

    let meta_path = proj_dir.join("project.json");
    let raw = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    let tmp = proj_dir.join("project.json.tmp");
    std::fs::write(&tmp, raw).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &meta_path).map_err(|e| e.to_string())?;

    Ok(json!({
        "project_id": pid,
        "title": clean_title,
        "updated_at": now_str,
        "path": proj_dir.display().to_string(),
    }))
}

pub fn load_project_from_disk(
    project_id: &str,
    projects_root: &Path,
    store: &SessionStore,
) -> Option<SessionRecord> {
    let proj_dir = resolve_project_dir(projects_root, project_id)?;
    let meta_path = proj_dir.join("project.json");
    if !meta_path.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(&meta_path).ok()?;
    let meta: Value = serde_json::from_str(&raw).ok()?;

    let cfg: CreateSessionRequest = meta
        .get("config")
        .and_then(|c| serde_json::from_value(c.clone()).ok())
        .unwrap_or_default();
    let rec = store.create_session(cfg);

    let media_src = proj_dir.join("media");
    if media_src.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&media_src) {
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_file() {
                    if let Some(name) = p.file_name() {
                        let _ = std::fs::copy(&p, rec.media_dir.join(name));
                    }
                }
            }
        }
    }

    store.hydrate_from_project(&rec.session_id, &meta)
}

pub fn delete_saved_project(project_id: &str, projects_root: &Path) -> bool {
    let Some(proj_dir) = resolve_project_dir(projects_root, project_id) else {
        return false;
    };
    if !proj_dir.is_dir() {
        return false;
    }
    std::fs::remove_dir_all(proj_dir).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_save_list_load_delete_cycle() {
        let base = std::env::temp_dir().join(format!("pd_proj_test_{}", Uuid::new_v4()));
        let projects_root = base.join("saved_projects");
        let store = SessionStore::new(base.join("runtime_media"), projects_root.clone());

        let rec = store.create_session(CreateSessionRequest {
            width_m: 5.0,
            length_m: 6.0,
            ..Default::default()
        });
        std::fs::write(rec.media_dir.join("source_photo_0.png"), b"img").unwrap();

        let summary = save_project_to_disk(&rec, "Living Room", &projects_root).unwrap();
        let pid = summary["project_id"].as_str().unwrap();

        let list = list_saved_projects(&projects_root);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["title"], "Living Room");

        let loaded = load_project_from_disk(pid, &projects_root, &store).unwrap();
        assert_eq!(loaded.config["width_m"], 5.0);
        assert!(loaded.media_dir.join("source_photo_0.png").is_file());

        assert!(!delete_saved_project("../escape", &projects_root));
        assert!(delete_saved_project(pid, &projects_root));
        assert!(list_saved_projects(&projects_root).is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }
}
