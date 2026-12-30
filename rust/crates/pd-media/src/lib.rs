//! Pure-Rust media generators for ProjectDesign Studio (Stage 3):
//! - 2D architectural floorplan (`2300×1560` PNG)
//! - Presentation collage builder (PNG)
//! - Multi-page PDF 1.4 album exporter (full Cyrillic support)
//! - Diagnostic logs ZIP exporter

pub mod bundle;
pub mod canvas;
pub mod collage;
pub mod floorplan;
pub mod logs_zip;
pub mod pdf;

#[cfg(test)]
mod tests {
    use super::*;
    use image::DynamicImage;
    use pd_core::ops_journal::OpsJournal;
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn floorplan_generates_exact_2300x1560_png() {
        let layout = json!({
            "items": [
                { "label": "Диван", "x_m": 1.6, "y_m": 2.0, "w_m": 2.1, "d_m": 0.9, "color": "#475569" }
            ]
        });
        let png = floorplan::generate_floorplan_png(
            "Гостиная",
            4.2,
            5.0,
            2.7,
            "Сверху (Север)",
            "Снизу (Юг)",
            "Стандарт",
            Some(&layout),
        );
        let decoded = image::load_from_memory(&png).expect("valid PNG");
        assert_eq!(decoded.width(), floorplan::FLOORPLAN_W);
        assert_eq!(decoded.height(), floorplan::FLOORPLAN_H);
    }

    #[test]
    fn collage_and_pdf_generate_valid_artifacts() {
        let shot_img = DynamicImage::new_rgb8(640, 480);
        let shots = [collage::CollageShot {
            label: "Ракурс 1 (Сканди)".into(),
            image: shot_img,
        }];
        let palette = [json!({ "name": "Дуб светлый", "hex": "#c8b39a" })];
        let fp = floorplan::generate_floorplan_png("Спальня", 3.5, 4.0, 2.7, "Север", "Юг", "Базовый", None);

        let (col_png, cw, ch) = collage::build_collage_png(collage::CollageOptions {
            shots: &shots,
            theme: "light",
            title: "ДИЗАЙН-ПРОЕКТ ИНТЕРЬЕРА",
            subtitle: "Спальня • 14 м²",
            floorplan_png: Some(&fp),
            palette: Some(&palette),
            show_labels: true,
        });
        assert_eq!(cw, 1920);
        assert_eq!(ch, 1280);
        assert!(image::load_from_memory(&col_png).is_ok());

        let est = [json!({ "item": "Кровать 160×200", "size": "1.6×2.0 м", "price_num": 65000.0, "included": true })];
        let pdf_bytes = pdf::build_pdf_bytes(pdf::PdfAlbumInput {
            project_title: "Спальня Сканди",
            room_type: "Спальня",
            style_name: "Скандинавский",
            designer_name: "Treon96",
            client_note: "Тёплый свет и светлый дуб.",
            width_m: 3.5,
            length_m: 4.0,
            height_m: 2.7,
            palette: &palette,
            floorplan_png: Some(&fp),
            collage_png: Some(&col_png),
            estimate_rows: &est,
            include_floorplan: true,
            include_estimate: true,
            include_palette: true,
        });
        assert!(pdf_bytes.starts_with(b"%PDF-1.4"));
        assert!(pdf_bytes.ends_with(b"%%EOF\n"));
        assert!(pdf_bytes.len() > 20_000);
    }

    #[test]
    fn logs_zip_contains_all_expected_files() {
        let j = OpsJournal::new();
        j.record_op(Some("s1"), "test", "hello", "info", "backend", Some(0.5), None);
        let entries = j.get_ops(Some("s1"), 100, None);
        let logs_dir = std::env::temp_dir().join(format!("pd_logs_zip_{}", std::process::id()));
        let (raw, fname, saved) = logs_zip::build_logs_zip("s1", &entries, None, &logs_dir).unwrap();
        assert!(fname.ends_with(".zip"));
        assert!(saved.is_file());

        let mut archive = zip::ZipArchive::new(Cursor::new(raw)).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().to_string())
            .collect();
        for expected in ["operations.log", "operations_journal.json", "session_summary.json", "system_env.txt"] {
            assert!(names.contains(&expected.to_string()), "missing {expected}");
        }
        let _ = std::fs::remove_dir_all(&logs_dir);
    }

    #[test]
    fn csv_sanitization_blocks_formula_injection_and_bundle_zips() {
        assert_eq!(bundle::sanitize_csv_cell("=SUM(A1:A2)"), "'=SUM(A1:A2)");
        assert_eq!(bundle::sanitize_csv_cell("+cmd|' /C calc'!A0"), "'+cmd|' /C calc'!A0");
        assert_eq!(bundle::sanitize_csv_cell("@evil"), "'@evil");
        assert_eq!(bundle::sanitize_csv_cell("-100"), "'-100");
        assert_eq!(bundle::sanitize_csv_cell("a;b\nc"), "a,b c");
        assert_eq!(bundle::sanitize_csv_cell("Обычный текст"), "Обычный текст");

        let rows = [json!({ "item": "=Диван", "size": "2 м", "price_num": 50000.0 })];
        let csv = String::from_utf8(bundle::build_estimate_csv(&rows)).unwrap();
        assert!(csv.starts_with('\u{feff}'));
        assert!(csv.contains("'=Диван"));

        let zip_bytes = bundle::build_design_bundle_zip(bundle::DesignBundleInput {
            style_name: "Сканди (Scandi)",
            floorplan_png: b"\x89PNG",
            pdf_bytes: b"%PDF-1.4",
            estimate_rows: &rows,
            collages: &[],
            gallery_images: &[],
        })
        .unwrap();
        let archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
        assert_eq!(archive.len(), 3);
    }
}
