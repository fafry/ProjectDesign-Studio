//! Diagnostic ZIP exporter matching `backend/ops_journal.py::build_logs_zip`.

use chrono::Local;
use pd_core::ops_journal::OpLogEntry;
use pd_core::session_store::SessionRecord;
use serde_json::json;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub fn build_logs_zip(
    sid: &str,
    entries: &[OpLogEntry],
    session: Option<&SessionRecord>,
    logs_dir: &Path,
) -> std::io::Result<(Vec<u8>, String, PathBuf)> {
    let _ = std::fs::create_dir_all(logs_dir);
    let stamp = Local::now().format("%Y%m%d_%H%M%S");
    let fname = format!("projectdesign_logs_{sid}_{stamp}.zip");
    let saved_path = logs_dir.join(&fname);

    let mut readable = String::new();
    for e in entries {
        let dur = e
            .duration_s
            .map(|d| format!(" ({d}s)"))
            .unwrap_or_default();
        let det = if e.details.is_object() && !e.details.as_object().is_some_and(|m| m.is_empty()) {
            format!(" | {}", e.details)
        } else {
            String::new()
        };
        readable.push_str(&format!(
            "[{}] [{:<5}] [{}/{}]{} {}{}\n",
            e.ts,
            e.level.to_ascii_uppercase(),
            e.source,
            e.stage,
            dur,
            e.message,
            det
        ));
    }

    let summary = json!({
        "session_id": sid,
        "exported_at": Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "entries_count": entries.len(),
        "error_count": entries.iter().filter(|e| e.level == "error").count(),
        "config": session.map(|s| s.config.clone()).unwrap_or_else(|| json!({})),
        "active_variant_style": session.and_then(|s| s.active_variant_style.clone()),
        "source_media_count": session.map_or(0, |s| s.source_media.len()),
        "variants": session.map(|s| s.variants.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
        "layout_variants": session.map(|s| s.layout_variants.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
    });

    let env_txt = format!(
        "Generated: {}\nOS: {} {}\nBackend: Rust (pd-server)\n",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );

    let mut buf = Cursor::new(Vec::new());
    {
        let mut zf = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        zf.start_file("operations.log", opts)
            .map_err(std::io::Error::other)?;
        zf.write_all(readable.as_bytes())?;

        zf.start_file("operations_journal.json", opts)
            .map_err(std::io::Error::other)?;
        zf.write_all(serde_json::to_string_pretty(entries).unwrap_or_default().as_bytes())?;

        zf.start_file("session_summary.json", opts)
            .map_err(std::io::Error::other)?;
        zf.write_all(serde_json::to_string_pretty(&summary).unwrap_or_default().as_bytes())?;

        zf.start_file("system_env.txt", opts)
            .map_err(std::io::Error::other)?;
        zf.write_all(env_txt.as_bytes())?;

        zf.finish().map_err(std::io::Error::other)?;
    }

    let raw = buf.into_inner();
    let _ = std::fs::write(&saved_path, &raw);
    Ok((raw, fname, saved_path))
}
