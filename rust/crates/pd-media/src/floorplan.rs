//! 2D architectural floorplan generator (`2300×1560` PNG) with synchronized room passport,
//! window/door openings, furniture items from `layout_3d`, and dimension annotations.

use crate::canvas::{
    draw_arc, draw_line, draw_text, draw_text_centered, encode_png, fill_circle, fill_rect,
    parse_hex_color, stroke_rect,
};
use image::{Rgba, RgbaImage};
use serde_json::Value;

pub const FLOORPLAN_W: u32 = 2300;
pub const FLOORPLAN_H: u32 = 1560;

#[allow(clippy::too_many_arguments)]
pub fn generate_floorplan_png(
    room_type: &str,
    width_m: f64,
    length_m: f64,
    height_m: f64,
    window_wall: &str,
    door_wall: &str,
    budget_label: &str,
    layout_3d: Option<&Value>,
) -> Vec<u8> {
    let w_m = width_m.clamp(1.0, 30.0);
    let l_m = length_m.clamp(1.0, 30.0);
    let h_m = height_m.clamp(2.0, 6.0);
    let area = w_m * l_m;

    let mut img = RgbaImage::from_pixel(FLOORPLAN_W, FLOORPLAN_H, Rgba([248, 249, 251, 255]));
    let ink = Rgba([26, 32, 44, 255]);
    let muted = Rgba([100, 116, 139, 255]);
    let accent = Rgba([42, 111, 151, 255]);
    let grid = Rgba([226, 232, 240, 255]);

    // Subtle engineering grid
    let step = 40i32;
    for x in (0..FLOORPLAN_W as i32).step_by(step as usize) {
        fill_rect(&mut img, x, 0, 1, FLOORPLAN_H as i32, grid);
    }
    for y in (0..FLOORPLAN_H as i32).step_by(step as usize) {
        fill_rect(&mut img, 0, y, FLOORPLAN_W as i32, 1, grid);
    }

    // Outer frame & header band
    stroke_rect(&mut img, 28, 28, FLOORPLAN_W as i32 - 56, FLOORPLAN_H as i32 - 56, 3, ink);
    fill_rect(&mut img, 31, 31, FLOORPLAN_W as i32 - 62, 118, Rgba([19, 27, 38, 255]));
    draw_text(
        &mut img,
        66,
        54,
        "2D-ЧЕРТЁЖ ПЛАНИРОВКИ ПОМЕЩЕНИЯ",
        40.0,
        true,
        Rgba([245, 247, 250, 255]),
    );
    let sub = format!(
        "{room_type}   •   {w_m:.2} × {l_m:.2} м   •   Площадь: {area:.2} м²   •   Потолок: {h_m:.2} м"
    );
    draw_text(&mut img, 68, 102, &sub, 24.0, false, Rgba([190, 204, 220, 255]));

    // Drawing area for room (left ~72%), passport sidebar (right ~25%)
    let draw_x = 130.0f32;
    let draw_y = 260.0f32;
    let draw_w = 1480.0f32;
    let draw_h = 1140.0f32;

    let scale = (draw_w / w_m as f32).min(draw_h / l_m as f32) * 0.82;
    let rw = (w_m as f32 * scale).round() as i32;
    let rh = (l_m as f32 * scale).round() as i32;
    let rx = (draw_x + (draw_w - rw as f32) * 0.5).round() as i32;
    let ry = (draw_y + (draw_h - rh as f32) * 0.5).round() as i32;

    // Room floor & thick walls
    fill_rect(&mut img, rx, ry, rw, rh, Rgba([255, 255, 255, 255]));
    // 0.5 m inner meter grid
    let half_m_px = (0.5 * scale as f64).max(18.0) as i32;
    for gx in (rx..rx + rw).step_by(half_m_px as usize) {
        fill_rect(&mut img, gx, ry, 1, rh, Rgba([239, 243, 247, 255]));
    }
    for gy in (ry..ry + rh).step_by(half_m_px as usize) {
        fill_rect(&mut img, rx, gy, rw, 1, Rgba([239, 243, 247, 255]));
    }

    let wall_t = 18i32;
    stroke_rect(&mut img, rx, ry, rw, rh, wall_t, ink);

    // Draw window symbol
    let win_low = window_wall.to_ascii_lowercase();
    let win_len = ((rw.min(rh) as f32) * 0.42).clamp(90.0, 420.0) as i32;
    if win_low.contains("север") || win_low.contains("сверху") || win_low.contains("north") {
        let wx = rx + (rw - win_len) / 2;
        fill_rect(&mut img, wx, ry - 1, win_len, wall_t + 2, Rgba([186, 230, 253, 255]));
        stroke_rect(&mut img, wx, ry, win_len, wall_t, 2, accent);
        draw_text_centered(&mut img, wx + win_len / 2, ry - 36, "ОКНО", 20.0, true, accent);
    } else if win_low.contains("юг") || win_low.contains("снизу") || win_low.contains("south") {
        let wx = rx + (rw - win_len) / 2;
        fill_rect(&mut img, wx, ry + rh - wall_t - 1, win_len, wall_t + 2, Rgba([186, 230, 253, 255]));
        stroke_rect(&mut img, wx, ry + rh - wall_t, win_len, wall_t, 2, accent);
        draw_text_centered(&mut img, wx + win_len / 2, ry + rh + 12, "ОКНО", 20.0, true, accent);
    } else if win_low.contains("запад") || win_low.contains("слева") || win_low.contains("west") {
        let wy = ry + (rh - win_len) / 2;
        fill_rect(&mut img, rx - 1, wy, wall_t + 2, win_len, Rgba([186, 230, 253, 255]));
        stroke_rect(&mut img, rx, wy, wall_t, win_len, 2, accent);
    } else {
        let wy = ry + (rh - win_len) / 2;
        fill_rect(&mut img, rx + rw - wall_t - 1, wy, wall_t + 2, win_len, Rgba([186, 230, 253, 255]));
        stroke_rect(&mut img, rx + rw - wall_t, wy, wall_t, win_len, 2, accent);
    }

    // Draw door opening & swing arc
    let door_low = door_wall.to_ascii_lowercase();
    let door_w = (0.9 * scale as f64).clamp(64.0, 180.0) as i32;
    if door_low.contains("север") || door_low.contains("сверху") || door_low.contains("north") {
        let dx = rx + rw / 4;
        fill_rect(&mut img, dx, ry - 2, door_w, wall_t + 4, Rgba([255, 255, 255, 255]));
        draw_line(&mut img, dx as f32, (ry + wall_t) as f32, dx as f32, (ry + wall_t + door_w) as f32, 4.0, accent);
        draw_arc(&mut img, dx as f32, (ry + wall_t) as f32, door_w as f32, 0.0, std::f32::consts::FRAC_PI_2, 2.0, accent);
    } else {
        let dx = rx + (rw - door_w) / 2;
        fill_rect(&mut img, dx, ry + rh - wall_t - 2, door_w, wall_t + 4, Rgba([255, 255, 255, 255]));
        draw_line(&mut img, dx as f32, (ry + rh - wall_t) as f32, dx as f32, (ry + rh - wall_t - door_w) as f32, 4.0, accent);
        draw_arc(&mut img, dx as f32, (ry + rh - wall_t) as f32, door_w as f32, -std::f32::consts::FRAC_PI_2, 0.0, 2.0, accent);
        draw_text_centered(&mut img, dx + door_w / 2, ry + rh + 14, "ДВЕРЬ 0.90 м", 19.0, true, ink);
    }

    // Draw furniture items from live layout_3d
    let items = layout_3d
        .and_then(|l| l.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    for it in &items {
        let ix = it["x_m"].as_f64().unwrap_or(w_m * 0.5) as f32;
        let iy = it["y_m"].as_f64().unwrap_or(l_m * 0.5) as f32;
        let iw = it["w_m"].as_f64().unwrap_or(0.8).max(0.15) as f32;
        let id = it["d_m"].as_f64().unwrap_or(0.8).max(0.15) as f32;
        let label = it["label"].as_str().unwrap_or("Объект");
        let base_col = parse_hex_color(it["color"].as_str().unwrap_or("#64748b"), Rgba([100, 116, 139, 255]));
        let fill_col = Rgba([base_col[0], base_col[1], base_col[2], 70]);

        let px = rx + ((ix - iw * 0.5) * scale).round() as i32;
        let py = ry + ((iy - id * 0.5) * scale).round() as i32;
        let pw = (iw * scale).round().max(18.0) as i32;
        let ph = (id * scale).round().max(18.0) as i32;

        fill_rect(&mut img, px, py, pw, ph, fill_col);
        stroke_rect(&mut img, px, py, pw, ph, 3, base_col);
        let short: String = label.chars().take(18).collect();
        draw_text_centered(&mut img, px + pw / 2, py + ph / 2 - 12, &short, 18.0, true, ink);
    }

    // Dimension lines (width top, length left)
    let dim_y = ry - 68;
    draw_line(&mut img, rx as f32, dim_y as f32, (rx + rw) as f32, dim_y as f32, 3.0, ink);
    draw_line(&mut img, rx as f32, (dim_y - 14) as f32, rx as f32, (dim_y + 14) as f32, 3.0, ink);
    draw_line(&mut img, (rx + rw) as f32, (dim_y - 14) as f32, (rx + rw) as f32, (dim_y + 14) as f32, 3.0, ink);
    draw_text_centered(&mut img, rx + rw / 2, dim_y - 34, &format!("{w_m:.2} м"), 24.0, true, ink);

    let dim_x = rx - 68;
    draw_line(&mut img, dim_x as f32, ry as f32, dim_x as f32, (ry + rh) as f32, 3.0, ink);
    draw_line(&mut img, (dim_x - 14) as f32, ry as f32, (dim_x + 14) as f32, ry as f32, 3.0, ink);
    draw_line(&mut img, (dim_x - 14) as f32, (ry + rh) as f32, (dim_x + 14) as f32, (ry + rh) as f32, 3.0, ink);
    draw_text(&mut img, dim_x - 50, ry + rh / 2 - 14, &format!("{l_m:.2} м"), 22.0, true, ink);

    // Right sidebar: room passport & legend
    let sx = 1690;
    let sw = FLOORPLAN_W as i32 - sx - 58;
    fill_rect(&mut img, sx, 200, sw, FLOORPLAN_H as i32 - 260, Rgba([255, 255, 255, 255]));
    stroke_rect(&mut img, sx, 200, sw, FLOORPLAN_H as i32 - 260, 2, Rgba([203, 213, 225, 255]));

    draw_text(&mut img, sx + 30, 232, "ПАСПОРТ ПОМЕЩЕНИЯ", 24.0, true, ink);
    fill_rect(&mut img, sx + 30, 270, sw - 60, 2, Rgba([226, 232, 240, 255]));

    let rows = [
        ("Тип комнаты", room_type.to_string()),
        ("Ширина × Длина", format!("{w_m:.2} × {l_m:.2} м")),
        ("Высота потолка", format!("{h_m:.2} м")),
        ("Площадь пола", format!("{area:.2} м²")),
        ("Периметр", format!("{:.2} м", 2.0 * (w_m + l_m))),
        ("Стена окна", window_wall.to_string()),
        ("Стена двери", door_wall.to_string()),
        ("Бюджет", budget_label.to_string()),
        ("Предметов 3D", items.len().to_string()),
    ];
    let mut cy = 300;
    for (k, v) in rows {
        draw_text(&mut img, sx + 30, cy, k, 19.0, false, muted);
        draw_text(&mut img, sx + 30, cy + 24, &v, 22.0, true, ink);
        cy += 72;
    }

    // Legend
    cy += 20;
    fill_rect(&mut img, sx + 30, cy, sw - 60, 2, Rgba([226, 232, 240, 255]));
    cy += 24;
    draw_text(&mut img, sx + 30, cy, "УСЛОВНЫЕ ОБОЗНАЧЕНИЯ", 20.0, true, ink);
    cy += 42;
    fill_rect(&mut img, sx + 30, cy + 4, 44, 16, ink);
    draw_text(&mut img, sx + 90, cy, "Несущие/внешние стены", 19.0, false, muted);
    cy += 38;
    fill_rect(&mut img, sx + 30, cy + 4, 44, 16, Rgba([186, 230, 253, 255]));
    stroke_rect(&mut img, sx + 30, cy + 4, 44, 16, 2, accent);
    draw_text(&mut img, sx + 90, cy, "Оконный проём", 19.0, false, muted);
    cy += 38;
    fill_circle(&mut img, sx + 52, cy + 12, 8, accent);
    draw_text(&mut img, sx + 90, cy, "Дверь (дуга открывания)", 19.0, false, muted);

    draw_text(
        &mut img,
        sx + 30,
        FLOORPLAN_H as i32 - 108,
        "ProjectDesign Studio • Rust Core",
        18.0,
        false,
        muted,
    );

    encode_png(&img)
}
