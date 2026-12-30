//! Presentation collage builder (PNG) supporting light/dark themes, auto/grid/presentation
//! layouts, optional labels, color palette strip, and embedded 2D floorplan thumbnail.

use crate::canvas::{
    blit_contain, blit_cover, draw_text, draw_text_centered, encode_png, fill_rect,
    parse_hex_color, stroke_rect,
};
use image::{DynamicImage, Rgba, RgbaImage};
use serde_json::Value;

pub struct CollageShot {
    pub label: String,
    pub image: DynamicImage,
}

pub struct CollageOptions<'a> {
    pub shots: &'a [CollageShot],
    pub theme: &'a str,
    pub title: &'a str,
    pub subtitle: &'a str,
    pub floorplan_png: Option<&'a [u8]>,
    pub palette: Option<&'a [Value]>,
    pub show_labels: bool,
}

pub fn build_collage_png(opts: CollageOptions<'_>) -> (Vec<u8>, u32, u32) {
    let dark = opts.theme.eq_ignore_ascii_case("dark");
    let bg = if dark { Rgba([13, 17, 23, 255]) } else { Rgba([246, 244, 239, 255]) };
    let card_bg = if dark { Rgba([24, 30, 39, 255]) } else { Rgba([255, 255, 255, 255]) };
    let fg = if dark { Rgba([241, 245, 249, 255]) } else { Rgba([26, 32, 44, 255]) };
    let muted = if dark { Rgba([148, 163, 184, 255]) } else { Rgba([100, 116, 139, 255]) };
    let border = if dark { Rgba([51, 65, 85, 255]) } else { Rgba([218, 214, 204, 255]) };

    let cw: u32 = 1920;
    let ch: u32 = 1280;
    let mut img = RgbaImage::from_pixel(cw, ch, bg);

    let pad = 42i32;
    let mut top = pad;
    if !opts.title.trim().is_empty() {
        draw_text(&mut img, pad, top, opts.title.trim(), 42.0, true, fg);
        top += 56;
        if !opts.subtitle.trim().is_empty() {
            draw_text(&mut img, pad, top, opts.subtitle.trim(), 22.0, false, muted);
            top += 40;
        }
    }

    let bottom_bar = if opts.palette.is_some_and(|p| !p.is_empty()) {
        92i32
    } else {
        pad
    };

    let area_x = pad;
    let area_y = top + 8;
    let area_w = cw as i32 - pad * 2;
    let area_h = ch as i32 - area_y - bottom_bar - 12;

    let n = opts.shots.len();
    let fp_slot = opts.floorplan_png.is_some() && n >= 1;
    let grid_w = if fp_slot { (area_w as f32 * 0.68) as i32 } else { area_w };

    if n > 0 {
        let cols = if n == 1 { 1 } else if n <= 4 { 2 } else { 3 };
        let rows = n.div_ceil(cols);
        let gap = 18i32;
        let cell_w = (grid_w - gap * (cols as i32 - 1)) / cols as i32;
        let cell_h = (area_h - gap * (rows as i32 - 1)) / rows as i32;

        for (i, shot) in opts.shots.iter().enumerate() {
            let r = i / cols;
            let c = i % cols;
            let x = area_x + c as i32 * (cell_w + gap);
            let y = area_y + r as i32 * (cell_h + gap);

            fill_rect(&mut img, x, y, cell_w, cell_h, card_bg);
            blit_cover(
                &mut img,
                &shot.image,
                x + 4,
                y + 4,
                (cell_w - 8).max(1) as u32,
                (cell_h - 8).max(1) as u32,
            );
            stroke_rect(&mut img, x, y, cell_w, cell_h, 2, border);

            if opts.show_labels && !shot.label.trim().is_empty() {
                let lbl_h = 38;
                fill_rect(&mut img, x + 4, y + cell_h - lbl_h - 4, cell_w - 8, lbl_h, Rgba([11, 14, 17, 195]));
                let short: String = shot.label.trim().chars().take(40).collect();
                draw_text(&mut img, x + 16, y + cell_h - lbl_h + 4, &short, 20.0, true, Rgba([248, 250, 252, 255]));
            }
        }
    } else {
        fill_rect(&mut img, area_x, area_y, grid_w, area_h, card_bg);
        stroke_rect(&mut img, area_x, area_y, grid_w, area_h, 2, border);
        draw_text_centered(&mut img, area_x + grid_w / 2, area_y + area_h / 2 - 16, "Нет выбранных ракурсов", 28.0, true, muted);
    }

    if fp_slot {
        if let Some(fp_bytes) = opts.floorplan_png {
            let fx = area_x + grid_w + 20;
            let fw = area_w - grid_w - 20;
            fill_rect(&mut img, fx, area_y, fw, area_h, Rgba([255, 255, 255, 255]));
            stroke_rect(&mut img, fx, area_y, fw, area_h, 2, border);
            if let Ok(fp_img) = image::load_from_memory(fp_bytes) {
                blit_contain(&mut img, &fp_img, fx + 8, area_y + 8, (fw - 16).max(1) as u32, (area_h - 16).max(1) as u32);
            }
        }
    }

    // Color palette footer
    if let Some(pal) = opts.palette.filter(|p| !p.is_empty()) {
        let py = ch as i32 - bottom_bar + 12;
        let sw = (area_w / pal.len().min(6) as i32) - 12;
        for (idx, c) in pal.iter().take(6).enumerate() {
            let hex = c["hex"].as_str().unwrap_or("#64748b");
            let name = c["name"].as_str().unwrap_or(hex);
            let col = parse_hex_color(hex, Rgba([100, 116, 139, 255]));
            let sx = pad + idx as i32 * (sw + 12);
            fill_rect(&mut img, sx, py, sw, 40, col);
            stroke_rect(&mut img, sx, py, sw, 40, 1, border);
            draw_text(&mut img, sx, py + 46, name, 16.0, false, muted);
        }
    }

    (encode_png(&img), cw, ch)
}
