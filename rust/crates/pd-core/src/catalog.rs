//! Embedded static style definitions, edit presets, room types, and shooting guide SVG.
//! Generated directly from `modules/ai_architect.py` and `modules/video_processor.py` for 1:1 parity.

use serde_json::{json, Map, Value};
use std::sync::OnceLock;

const STYLES_JSON: &str = include_str!("../data/styles.json");
const INTERIOR_PRESETS_JSON: &str = include_str!("../data/interior_edit_presets.json");
const EXTERIOR_PRESETS_JSON: &str = include_str!("../data/exterior_edit_presets.json");
const ROOM_PROMPTS_JSON: &str = include_str!("../data/room_furniture_prompts.json");
const SHOOTING_GUIDE_SVG: &str = include_str!("../data/shooting_guide.svg");

pub const DEFAULT_ROOM_TYPE: &str = "✨ Авто (определить по фото и тексту)";

fn parse_once(lock: &'static OnceLock<Value>, raw: &str) -> &'static Value {
    lock.get_or_init(|| serde_json::from_str(raw).expect("embedded catalog JSON must be valid"))
}

/// Returns the exact response payload for `GET /api/styles`.
pub fn styles_response() -> Value {
    static STYLES: OnceLock<Value> = OnceLock::new();
    static INTERIOR: OnceLock<Value> = OnceLock::new();
    static EXTERIOR: OnceLock<Value> = OnceLock::new();

    let mut out = match parse_once(&STYLES, STYLES_JSON) {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    out.insert(
        "interior_edit_presets".to_string(),
        parse_once(&INTERIOR, INTERIOR_PRESETS_JSON).clone(),
    );
    out.insert(
        "exterior_edit_presets".to_string(),
        parse_once(&EXTERIOR, EXTERIOR_PRESETS_JSON).clone(),
    );
    Value::Object(out)
}

/// Number of built-in interior styles.
pub fn styles_count() -> usize {
    styles_response()
        .get("styles")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

/// Returns `[DEFAULT_ROOM_TYPE, ...room_keys]` matching `/api/health`.
pub fn room_types() -> Vec<String> {
    static ROOMS: OnceLock<Value> = OnceLock::new();
    let mut out = vec![DEFAULT_ROOM_TYPE.to_string()];
    if let Value::Object(map) = parse_once(&ROOMS, ROOM_PROMPTS_JSON) {
        out.extend(map.keys().cloned());
    }
    out
}

/// Returns the exact response payload for `GET /api/guide`.
pub fn guide_response() -> Value {
    json!({
        "svg": SHOOTING_GUIDE_SVG,
        "video_tips": {
            "duration": "15–25 секунд для плавного полного круга 360° без рывков (или 8–12 сек для одной стены)",
            "trajectory": "Встаньте в центр помещения на высоте ~1.4–1.5 м и плавно поворачивайтесь. Для маленьких комнат снимайте вертикально (0.5x), для просторных — горизонтально",
            "lens": "Широкоугольный объектив 0.5x/0.6x или 1x, не меняйте зум во время записи",
            "lighting": "Включите ровный свет и зафиксируйте экспозицию (AE/AF Lock) на стене средней яркости",
            "distance": "Не подносите камеру ближе 0.8–1.0 м к откосам, шторам и крупной мебели",
        },
        "photo_tips": {
            "recommended_count": "6–10 фото по кругу (для вертикальной съёмки в маленькой комнате оптимально 8–10 фото с шагом 35–45°, для горизонтальной 4–6 фото)",
            "overlap": "Нахлёст соседних кадров 25–30% для точной 3D-сшивки",
            "single_photo_note": "1 фото подходит для быстрой концепции и осмотра 2.5D; 6–12 фото или видео 20–25 сек открывают полную 3D-сцену 360°",
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_matches_python_counts() {
        let s = styles_response();
        assert_eq!(styles_count(), 16);
        assert_eq!(s["interior_edit_presets"].as_object().unwrap().len(), 7);
        assert_eq!(s["exterior_edit_presets"].as_object().unwrap().len(), 6);
        assert_eq!(room_types().len(), 9); // 1 auto + 8 room keys
        assert!(guide_response()["svg"].as_str().unwrap().contains("<svg"));
    }
}
