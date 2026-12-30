//! Estimate CSV exporter (with spreadsheet formula-injection neutralization)
//! and full design-project ZIP bundle builder.

use serde_json::Value;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// Neutralizes Excel/Calc formula injection (`=`, `+`, `-`, `@`, `\t`, `\r`)
/// and normalizes delimiters for semicolon-separated Russian CSV exports.
pub fn sanitize_csv_cell(raw: &str) -> String {
    let mut s = raw
        .replace(['\r', '\n'], " ")
        .replace(';', ",");
    if let Some(first) = s.chars().next() {
        if matches!(first, '=' | '+' | '-' | '@' | '\t') {
            s.insert(0, '\'');
        }
    }
    if s.contains('"') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

/// Builds a UTF-8-with-BOM semicolon-delimited estimate CSV matching `backend/main.py`.
pub fn build_estimate_csv(rows: &[Value]) -> Vec<u8> {
    let mut lines = vec!["Позиция;Габариты;Источник;Стоимость;Ссылка;Комментарий".to_string()];
    for row in rows {
        let item = row["item"]
            .as_str()
            .or_else(|| row["name"].as_str())
            .unwrap_or("");
        let size = row["size"]
            .as_str()
            .or_else(|| row["qty"].as_str())
            .unwrap_or("—");
        let src = row["source_tag"].as_str().unwrap_or("");
        let price_owned;
        let price = if let Some(s) = row["price"].as_str().or_else(|| row["cost_str"].as_str()) {
            s
        } else if let Some(n) = row["price_num"].as_f64() {
            price_owned = format!("{n:.0} ₽");
            price_owned.as_str()
        } else {
            row["price_text"].as_str().unwrap_or("—")
        };
        let url = row["url"].as_str().unwrap_or("");
        let note = row["note"].as_str().unwrap_or("");

        lines.push(
            [item, size, src, price, url, note]
                .into_iter()
                .map(sanitize_csv_cell)
                .collect::<Vec<_>>()
                .join(";"),
        );
    }
    let mut out = String::from("\u{feff}");
    out.push_str(&lines.join("\n"));
    out.into_bytes()
}

pub fn safe_style_slug(style_name: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in style_name.chars() {
        let ok = ch.is_alphanumeric() || ch == '_' || ch == '-';
        if ok {
            out.push(ch);
            prev_us = false;
        } else if !prev_us {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "design".to_string()
    } else {
        trimmed.to_string()
    }
}

pub struct DesignBundleInput<'a> {
    pub style_name: &'a str,
    pub floorplan_png: &'a [u8],
    pub pdf_bytes: &'a [u8],
    pub estimate_rows: &'a [Value],
    pub collages: &'a [(String, Vec<u8>)],
    pub gallery_images: &'a [(String, Vec<u8>)],
}

pub fn build_design_bundle_zip(input: DesignBundleInput<'_>) -> std::io::Result<Vec<u8>> {
    let slug = safe_style_slug(input.style_name);
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zf = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        for (idx, (_name, bytes)) in input.gallery_images.iter().enumerate() {
            zf.start_file(format!("renders_gallery/{slug}_shot_{}.png", idx + 1), opts)
                .map_err(std::io::Error::other)?;
            zf.write_all(bytes)?;
        }

        for (idx, (_name, bytes)) in input.collages.iter().enumerate() {
            zf.start_file(format!("collages/{slug}_collage_{}.png", idx + 1), opts)
                .map_err(std::io::Error::other)?;
            zf.write_all(bytes)?;
        }

        if !input.floorplan_png.is_empty() {
            zf.start_file(format!("floorplan_{slug}.png"), opts)
                .map_err(std::io::Error::other)?;
            zf.write_all(input.floorplan_png)?;
        }

        if !input.estimate_rows.is_empty() {
            let csv = build_estimate_csv(input.estimate_rows);
            zf.start_file(format!("estimate_{slug}.csv"), opts)
                .map_err(std::io::Error::other)?;
            zf.write_all(&csv)?;
        }

        if !input.pdf_bytes.is_empty() {
            zf.start_file(format!("design_project_{slug}.pdf"), opts)
                .map_err(std::io::Error::other)?;
            zf.write_all(input.pdf_bytes)?;
        }

        zf.finish().map_err(std::io::Error::other)?;
    }
    Ok(buf.into_inner())
}
