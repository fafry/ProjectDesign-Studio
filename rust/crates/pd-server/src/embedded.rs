//! Compile-time embedded frontend (`ProjectDesign App/frontend/`, including Three.js & 54 `.glb`)
//! and HQ textures (`ProjectDesign App/assets_hq/textures/`) so a single `pd-tauri.exe` works
//! standalone from any folder without cloning the repository.

use include_dir::{include_dir, Dir};

static FRONTEND_DIR: Dir<'_> =
    include_dir!("$CARGO_MANIFEST_DIR/../../../ProjectDesign App/frontend");
static HQ_TEXTURES_DIR: Dir<'_> =
    include_dir!("$CARGO_MANIFEST_DIR/../../../ProjectDesign App/assets_hq/textures");

/// Normalizes a relative asset path to forward slashes and blocks traversal (`..`, absolute roots).
fn clean_rel_path(rel: &str) -> Option<String> {
    let trimmed = rel.trim().trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return None;
    }
    Some(normalized)
}

pub fn get_frontend_file(rel_path: &str) -> Option<&'static [u8]> {
    let key = clean_rel_path(rel_path)?;
    FRONTEND_DIR.get_file(&key).map(|f| f.contents())
}

pub fn get_hq_texture_file(rel_path: &str) -> Option<&'static [u8]> {
    let key = clean_rel_path(rel_path)?;
    HQ_TEXTURES_DIR.get_file(&key).map(|f| f.contents())
}

pub fn content_type_for_path(path: &str) -> &'static str {
    let ext = path
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "glb" => "model/gltf-binary",
        "gltf" => "model/gltf+json",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_frontend_and_hq_textures_present() {
        assert!(get_frontend_file("index.html").is_some());
        assert!(get_frontend_file("app.js").is_some());
        assert!(get_frontend_file("scene3d.js").is_some());
        assert!(get_frontend_file("assets/three.min.js").is_some());
        assert!(get_frontend_file("models/toilet.glb").is_some());
        assert!(get_hq_texture_file("wood_oak_floor/diff.jpg").is_some());
        assert!(get_frontend_file("../Cargo.toml").is_none());
        assert!(get_hq_texture_file("..\\secret.txt").is_none());
    }
}
