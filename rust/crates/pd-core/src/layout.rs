//! 3D furniture catalog (54 items exported from `backend/layout_renderer.py`)
//! and default room layout initialization.

use serde_json::{json, Value};
use std::sync::OnceLock;

const FURNITURE_CATALOG_JSON: &str = include_str!("../data/furniture_catalog.json");

/// Returns the embedded 54-item furniture catalog for `GET /api/layout-catalog`.
pub fn furniture_catalog() -> &'static Value {
    static CAT: OnceLock<Value> = OnceLock::new();
    CAT.get_or_init(|| {
        serde_json::from_str(FURNITURE_CATALOG_JSON)
            .expect("embedded furniture_catalog.json must be valid")
    })
}

/// Builds a default rectangular 3D layout derived from session `config`.
pub fn build_initial_layout_3d(config: &Value) -> Value {
    let width_m = config["width_m"].as_f64().unwrap_or(3.2).clamp(1.0, 30.0);
    let length_m = config["length_m"].as_f64().unwrap_or(4.2).clamp(1.0, 30.0);
    let height_m = config["ceiling_h"].as_f64().unwrap_or(2.7).clamp(2.0, 6.0);
    let win = config["window_wall"].as_str().unwrap_or("Сверху (Север)");
    let door = config["door_wall"].as_str().unwrap_or("Снизу (Юг)");
    let window_wall = if win.contains("Авто") || win.is_empty() {
        "Сверху (Север)"
    } else {
        win
    };
    let door_wall = if door.contains("Авто") || door.is_empty() {
        "Снизу (Юг)"
    } else {
        door
    };

    json!({
        "width_m": width_m,
        "length_m": length_m,
        "height_m": height_m,
        "window_wall": window_wall,
        "door_wall": door_wall,
        "panoramic_window": true,
        "texture_mode": "design",
        "room_textures": Value::Null,
        "room_shape": "rect",
        "room_polygon": Value::Null,
        "shape_params": Value::Null,
        "items": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_54_items() {
        assert_eq!(furniture_catalog().as_array().unwrap().len(), 54);
    }
}
