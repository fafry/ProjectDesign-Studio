//! Pure-Rust multi-page PDF 1.4 album generator with full Cyrillic support.
//! Renders crisp A4 pages via `ab_glyph` + `image` (JPEG XObject streams) so Russian text,
//! swatches, floorplan, collage, and estimate tables look identical across every PDF viewer.

use crate::canvas::{
    blit_contain, draw_text, draw_wrapped_text, encode_jpeg, fill_rect, parse_hex_color, stroke_rect,
};
use chrono::Local;
use image::{Rgba, RgbaImage};
use serde_json::Value;

const PAGE_W: u32 = 1240; // A4 @ 150 DPI
const PAGE_H: u32 = 1754;
const PDF_PT_W: f32 = 595.28;
const PDF_PT_H: f32 = 841.89;

pub struct PdfAlbumInput<'a> {
    pub project_title: &'a str,
    pub room_type: &'a str,
    pub style_name: &'a str,
    pub designer_name: &'a str,
    pub client_note: &'a str,
    pub width_m: f64,
    pub length_m: f64,
    pub height_m: f64,
    pub palette: &'a [Value],
    pub floorplan_png: Option<&'a [u8]>,
    pub collage_png: Option<&'a [u8]>,
    pub estimate_rows: &'a [Value],
    pub include_floorplan: bool,
    pub include_estimate: bool,
    pub include_palette: bool,
}

pub fn build_pdf_bytes(input: PdfAlbumInput<'_>) -> Vec<u8> {
    let mut pages_jpeg: Vec<Vec<u8>> = Vec::new();
    let ink = Rgba([22, 28, 36, 255]);
    let muted = Rgba([100, 116, 139, 255]);
    let accent = Rgba([162, 125, 76, 255]);
    let paper = Rgba([249, 247, 242, 255]);

    // Page 1: Cover + Palette
    {
        let mut p = RgbaImage::from_pixel(PAGE_W, PAGE_H, paper);
        fill_rect(&mut p, 0, 0, PAGE_W as i32, 340, Rgba([19, 25, 34, 255]));
        draw_text(&mut p, 72, 92, "ДИЗАЙН-ПРОЕКТ ИНТЕРЬЕРА", 52.0, true, Rgba([248, 250, 252, 255]));
        let title = if input.project_title.trim().is_empty() {
            format!("{} • {}", input.room_type, input.style_name)
        } else {
            input.project_title.trim().to_string()
        };
        draw_text(&mut p, 74, 174, &title, 34.0, false, Rgba([212, 189, 152, 255]));
        let meta = format!(
            "Габариты: {:.2} × {:.2} × {:.2} м ({:.2} м²)   •   Дата: {}",
            input.width_m,
            input.length_m,
            input.height_m,
            input.width_m * input.length_m,
            Local::now().format("%d.%m.%Y")
        );
        draw_text(&mut p, 74, 246, &meta, 24.0, false, Rgba([180, 194, 210, 255]));

        let mut cy = 410;
        if let Some(col_bytes) = input.collage_png {
            if let Ok(col_img) = image::load_from_memory(col_bytes) {
                fill_rect(&mut p, 72, cy, PAGE_W as i32 - 144, 680, Rgba([255, 255, 255, 255]));
                blit_contain(&mut p, &col_img, 84, cy + 12, PAGE_W - 168, 656);
                stroke_rect(&mut p, 72, cy, PAGE_W as i32 - 144, 680, 2, Rgba([218, 213, 202, 255]));
                cy += 720;
            }
        }

        if !input.client_note.trim().is_empty() {
            draw_text(&mut p, 74, cy, "ЗАМЕТКА ДЛЯ КЛИЕНТА", 22.0, true, accent);
            cy = draw_wrapped_text(&mut p, 74, cy + 36, PAGE_W as i32 - 148, 34, input.client_note.trim(), 24.0, false, ink);
            cy += 24;
        }

        if input.include_palette && !input.palette.is_empty() {
            draw_text(&mut p, 74, cy, "ЦВЕТОВАЯ КАРТА", 22.0, true, accent);
            cy += 42;
            let count = input.palette.len().min(5);
            let sw = ((PAGE_W as i32 - 148) - 18 * (count as i32 - 1)) / count as i32;
            for (i, c) in input.palette.iter().take(count).enumerate() {
                let hex = c["hex"].as_str().unwrap_or("#64748b");
                let name = c["name"].as_str().unwrap_or(hex);
                let col = parse_hex_color(hex, Rgba([100, 116, 139, 255]));
                let sx = 74 + i as i32 * (sw + 18);
                fill_rect(&mut p, sx, cy, sw, 110, col);
                stroke_rect(&mut p, sx, cy, sw, 110, 2, Rgba([203, 213, 225, 255]));
                draw_text(&mut p, sx, cy + 122, name, 19.0, true, ink);
                draw_text(&mut p, sx, cy + 148, hex, 18.0, false, muted);
            }
        }

        let footer = if input.designer_name.trim().is_empty() {
            "ProjectDesign Studio • Страница 1".to_string()
        } else {
            format!("Дизайнер: {}  •  ProjectDesign Studio", input.designer_name.trim())
        };
        draw_text(&mut p, 74, PAGE_H as i32 - 70, &footer, 20.0, false, muted);
        pages_jpeg.push(encode_jpeg(&p, 88));
    }

    // Page 2: 2D Floorplan
    if input.include_floorplan {
        if let Some(fp_bytes) = input.floorplan_png {
            if let Ok(fp_img) = image::load_from_memory(fp_bytes) {
                let mut p = RgbaImage::from_pixel(PAGE_W, PAGE_H, Rgba([255, 255, 255, 255]));
                draw_text(&mut p, 72, 68, "2D-ЧЕРТЁЖ ПЛАНИРОВКИ", 42.0, true, ink);
                draw_text(&mut p, 72, 126, input.room_type, 24.0, false, muted);
                blit_contain(&mut p, &fp_img, 54, 210, PAGE_W - 108, 1240);
                stroke_rect(&mut p, 54, 210, PAGE_W as i32 - 108, 1240, 2, Rgba([203, 213, 225, 255]));
                draw_text(&mut p, 72, PAGE_H as i32 - 70, "ProjectDesign Studio • План помещения", 20.0, false, muted);
                pages_jpeg.push(encode_jpeg(&p, 88));
            }
        }
    }

    // Page 3: Estimate table
    if input.include_estimate {
        let mut p = RgbaImage::from_pixel(PAGE_W, PAGE_H, Rgba([255, 255, 255, 255]));
        draw_text(&mut p, 72, 68, "СПЕЦИФИКАЦИЯ И СМЕТА", 42.0, true, ink);
        fill_rect(&mut p, 72, 142, PAGE_W as i32 - 144, 48, Rgba([19, 25, 34, 255]));
        draw_text(&mut p, 92, 152, "Позиция", 22.0, true, Rgba([255, 255, 255, 255]));
        draw_text(&mut p, 640, 152, "Размер", 22.0, true, Rgba([255, 255, 255, 255]));
        draw_text(&mut p, 920, 152, "Цена, ₽", 22.0, true, Rgba([255, 255, 255, 255]));

        let mut cy = 204;
        let mut total = 0.0f64;
        if input.estimate_rows.is_empty() {
            draw_text(&mut p, 92, cy + 20, "Позиции сметы пока не добавлены.", 24.0, false, muted);
        } else {
            for (idx, row) in input.estimate_rows.iter().take(24).enumerate() {
                if !row["included"].as_bool().unwrap_or(true) {
                    continue;
                }
                if idx % 2 == 0 {
                    fill_rect(&mut p, 72, cy, PAGE_W as i32 - 144, 52, Rgba([248, 250, 252, 255]));
                }
                let item: String = row["item"].as_str().unwrap_or("—").chars().take(36).collect();
                let size: String = row["size"].as_str().unwrap_or("—").chars().take(18).collect();
                let price_str = if let Some(n) = row["price_num"].as_f64() {
                    total += n;
                    format!("{n:.0} ₽")
                } else {
                    row["price_text"].as_str().unwrap_or("—").to_string()
                };
                draw_text(&mut p, 92, cy + 12, &item, 21.0, false, ink);
                draw_text(&mut p, 640, cy + 12, &size, 20.0, false, muted);
                draw_text(&mut p, 920, cy + 12, &price_str, 21.0, true, ink);
                cy += 54;
            }
            fill_rect(&mut p, 72, cy + 16, PAGE_W as i32 - 144, 3, ink);
            draw_text(&mut p, 92, cy + 34, "ИТОГО:", 28.0, true, ink);
            draw_text(&mut p, 920, cy + 34, &format!("{total:.0} ₽"), 28.0, true, accent);
        }

        draw_text(&mut p, 72, PAGE_H as i32 - 70, "ProjectDesign Studio • Смета (черновик)", 20.0, false, muted);
        pages_jpeg.push(encode_jpeg(&p, 88));
    }

    wrap_jpegs_in_pdf(&pages_jpeg)
}

/// Builds a minimal valid PDF 1.4 document with one full-page JPEG XObject per input buffer.
fn wrap_jpegs_in_pdf(pages: &[Vec<u8>]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut offsets: Vec<usize> = vec![0]; // object 0 unused

    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let push_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };

    // Object 1: Catalog, Object 2: Pages
    let n = pages.len();
    let mut kids = Vec::with_capacity(n);
    for i in 0..n {
        let page_obj_id = 3 + i * 3;
        kids.push(format!("{page_obj_id} 0 R"));
    }

    push_obj(&mut out, &mut offsets, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
    push_obj(
        &mut out,
        &mut offsets,
        2,
        format!("<< /Type /Pages /Count {n} /Kids [{}] >>", kids.join(" ")).as_bytes(),
    );

    for (i, jpg) in pages.iter().enumerate() {
        let page_id = 3 + i * 3;
        let content_id = page_id + 1;
        let img_id = page_id + 2;

        let page_body = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PDF_PT_W:.2} {PDF_PT_H:.2}] \
/Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>"
        );
        push_obj(&mut out, &mut offsets, page_id, page_body.as_bytes());

        let stream = format!("q {PDF_PT_W:.2} 0 0 {PDF_PT_H:.2} 0 0 cm /Im0 Do Q\n");
        let content_body = format!(
            "<< /Length {} >>\nstream\n{stream}endstream",
            stream.len()
        );
        push_obj(&mut out, &mut offsets, content_id, content_body.as_bytes());

        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{img_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {PAGE_W} /Height {PAGE_H} \
/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                jpg.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(jpg);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    let total_objs = offsets.len();
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {total_objs}\n").as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}
