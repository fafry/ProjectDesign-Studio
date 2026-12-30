//! Minimal pure-Rust 2D RGBA canvas with Cyrillic TrueType text rendering via `ab_glyph`.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use image::{imageops::FilterType, DynamicImage, Rgba, RgbaImage};
use std::io::Cursor;
use std::sync::OnceLock;

pub struct Fonts {
    pub regular: Option<FontVec>,
    pub bold: Option<FontVec>,
}

impl Fonts {
    pub fn global() -> &'static Fonts {
        static FONTS: OnceLock<Fonts> = OnceLock::new();
        FONTS.get_or_init(|| Fonts {
            regular: load_first_font(&[
                r"C:\Windows\Fonts\segoeui.ttf",
                r"C:\Windows\Fonts\arial.ttf",
                r"C:\Windows\Fonts\calibri.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            ]),
            bold: load_first_font(&[
                r"C:\Windows\Fonts\segoeuib.ttf",
                r"C:\Windows\Fonts\arialbd.ttf",
                r"C:\Windows\Fonts\calibrib.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            ]),
        })
    }

    pub fn pick(&self, bold: bool) -> Option<&FontVec> {
        if bold {
            self.bold.as_ref().or(self.regular.as_ref())
        } else {
            self.regular.as_ref().or(self.bold.as_ref())
        }
    }
}

fn load_first_font(paths: &[&str]) -> Option<FontVec> {
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            if let Ok(font) = FontVec::try_from_vec(bytes) {
                return Some(font);
            }
        }
    }
    None
}

pub fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, color: Rgba<u8>) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let a = color[3] as f32 / 255.0;
    if a <= 0.0 {
        return;
    }
    let dst = img.get_pixel_mut(x as u32, y as u32);
    if a >= 0.999 {
        *dst = color;
        return;
    }
    let inv = 1.0 - a;
    dst[0] = (color[0] as f32 * a + dst[0] as f32 * inv).round() as u8;
    dst[1] = (color[1] as f32 * a + dst[1] as f32 * inv).round() as u8;
    dst[2] = (color[2] as f32 * a + dst[2] as f32 * inv).round() as u8;
    dst[3] = 255;
}

pub fn fill_rect(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, color: Rgba<u8>) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(img.width() as i32);
    let y1 = (y + h).min(img.height() as i32);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_pixel(img, px, py, color);
        }
    }
}

pub fn stroke_rect(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, thick: i32, color: Rgba<u8>) {
    let t = thick.max(1);
    fill_rect(img, x, y, w, t, color);
    fill_rect(img, x, y + h - t, w, t, color);
    fill_rect(img, x, y, t, h, color);
    fill_rect(img, x + w - t, y, t, h, color);
}

pub fn fill_circle(img: &mut RgbaImage, cx: i32, cy: i32, r: i32, color: Rgba<u8>) {
    let r2 = (r * r) as f32;
    for dy in -r..=r {
        for dx in -r..=r {
            if (dx * dx + dy * dy) as f32 <= r2 {
                blend_pixel(img, cx + dx, cy + dy, color);
            }
        }
    }
}

pub fn draw_line(
    img: &mut RgbaImage,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thick: f32,
    color: Rgba<u8>,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
    let r = (thick * 0.5).max(0.5);
    let ri = r.ceil() as i32;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let cx = x0 + dx * t;
        let cy = y0 + dy * t;
        for oy in -ri..=ri {
            for ox in -ri..=ri {
                let px = cx.round() as i32 + ox;
                let py = cy.round() as i32 + oy;
                if ((px as f32 - cx).powi(2) + (py as f32 - cy).powi(2)).sqrt() <= r + 0.35 {
                    blend_pixel(img, px, py, color);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_arc(
    img: &mut RgbaImage,
    cx: f32,
    cy: f32,
    radius: f32,
    start_rad: f32,
    end_rad: f32,
    thick: f32,
    color: Rgba<u8>,
) {
    let steps = ((end_rad - start_rad).abs() * radius * 1.5).ceil().max(12.0) as i32;
    let mut prev_x = cx + radius * start_rad.cos();
    let mut prev_y = cy + radius * start_rad.sin();
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let a = start_rad + (end_rad - start_rad) * t;
        let nx = cx + radius * a.cos();
        let ny = cy + radius * a.sin();
        draw_line(img, prev_x, prev_y, nx, ny, thick, color);
        prev_x = nx;
        prev_y = ny;
    }
}

pub fn measure_text(text: &str, px: f32, bold: bool) -> f32 {
    let Some(font) = Fonts::global().pick(bold) else {
        return text.chars().count() as f32 * px * 0.55;
    };
    let scaled = font.as_scaled(PxScale::from(px));
    text.chars()
        .map(|ch| scaled.h_advance(scaled.glyph_id(ch)))
        .sum()
}

pub fn draw_text(img: &mut RgbaImage, x: i32, y: i32, text: &str, px: f32, bold: bool, color: Rgba<u8>) {
    let Some(font) = Fonts::global().pick(bold) else {
        return;
    };
    let scale = PxScale::from(px);
    let scaled = font.as_scaled(scale);
    let baseline = y as f32 + scaled.ascent();
    let mut cursor_x = x as f32;

    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let alpha = (cov * color[3] as f32).round().clamp(0.0, 255.0) as u8;
                if alpha > 0 {
                    blend_pixel(
                        img,
                        bounds.min.x as i32 + gx as i32,
                        bounds.min.y as i32 + gy as i32,
                        Rgba([color[0], color[1], color[2], alpha]),
                    );
                }
            });
        }
        cursor_x += scaled.h_advance(gid);
    }
}

pub fn draw_text_centered(
    img: &mut RgbaImage,
    cx: i32,
    y: i32,
    text: &str,
    px: f32,
    bold: bool,
    color: Rgba<u8>,
) {
    let w = measure_text(text, px, bold);
    draw_text(img, cx - (w * 0.5).round() as i32, y, text, px, bold, color);
}

#[allow(clippy::too_many_arguments)]
pub fn draw_wrapped_text(
    img: &mut RgbaImage,
    x: i32,
    mut y: i32,
    max_w: i32,
    line_h: i32,
    text: &str,
    px: f32,
    bold: bool,
    color: Rgba<u8>,
) -> i32 {
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let cand = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if !line.is_empty() && measure_text(&cand, px, bold) > max_w as f32 {
                draw_text(img, x, y, &line, px, bold, color);
                y += line_h;
                line = word.to_string();
            } else {
                line = cand;
            }
        }
        if !line.is_empty() {
            draw_text(img, x, y, &line, px, bold, color);
        }
        y += line_h;
    }
    y
}

pub fn blit_cover(dst: &mut RgbaImage, src: &DynamicImage, dx: i32, dy: i32, dw: u32, dh: u32) {
    if dw == 0 || dh == 0 {
        return;
    }
    let resized = src.resize_to_fill(dw, dh, FilterType::Triangle).to_rgba8();
    image::imageops::overlay(dst, &resized, dx as i64, dy as i64);
}

pub fn blit_contain(dst: &mut RgbaImage, src: &DynamicImage, dx: i32, dy: i32, dw: u32, dh: u32) {
    if dw == 0 || dh == 0 {
        return;
    }
    let resized = src.resize(dw, dh, FilterType::Triangle).to_rgba8();
    let ox = dx + ((dw as i32 - resized.width() as i32) / 2);
    let oy = dy + ((dh as i32 - resized.height() as i32) / 2);
    image::imageops::overlay(dst, &resized, ox as i64, oy as i64);
}

pub fn parse_hex_color(hex: &str, fallback: Rgba<u8>) -> Rgba<u8> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&s[0..2], 16),
            u8::from_str_radix(&s[2..4], 16),
            u8::from_str_radix(&s[4..6], 16),
        ) {
            return Rgba([r, g, b, 255]);
        }
    }
    fallback
}

pub fn encode_png(img: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = DynamicImage::ImageRgba8(img.clone())
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png);
    out
}

pub fn encode_jpeg(img: &RgbaImage, quality: u8) -> Vec<u8> {
    let rgb = DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    let _ = enc.encode_image(&rgb);
    out
}
