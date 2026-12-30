#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use pd_core::{AppConfig, AppPaths};
use pd_server::{bind_and_build_router, ServerHandle};
use std::sync::Arc;
use tauri::{Manager, Url, WebviewUrl, WindowEvent};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let lan_mode = std::env::args().any(|a| a == "--lan")
        || std::env::var("PROJECTDESIGN_LAN")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    let no_worker = std::env::args().any(|a| a == "--no-worker")
        || std::env::var("PROJECTDESIGN_NO_WORKER")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let eager_worker = std::env::args().any(|a| a == "--eager-worker")
        || std::env::var("PROJECTDESIGN_EAGER_WORKER")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    let paths = AppPaths::resolve(None);
    let mut config = AppConfig::new(paths);
    config.lan_mode = lan_mode;
    config.eager_start_worker = eager_worker && !no_worker;
    if no_worker {
        config.worker_mode = pd_core::WorkerMode::Disabled;
    }
    config.api_token = std::env::var("PROJECTDESIGN_API_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty());

    // Prefer port 8765 for Android Wi-Fi LAN compatibility; fall back to ephemeral port if busy.
    if let Ok(port_str) = std::env::var("PROJECTDESIGN_PORT") {
        if let Ok(p) = port_str.parse::<u16>() {
            config.port = p;
        }
    }

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to start Tokio runtime"),
    );

    let (listener, router, handle): (_, _, ServerHandle) = rt
        .block_on(bind_and_build_router(config))
        .expect("failed to bind local pd-server");

    let local_url = handle.local_url();
    let shutdown_handle = handle.clone();
    let server_rt = rt.clone();

    server_rt.spawn(async move {
        if let Err(err) = pd_server::serve(listener, router, shutdown_handle).await {
            tracing::error!(error = %err, "pd-server exited with error");
        }
    });

    let nav_url = Url::parse(&local_url).expect("invalid local server URL");
    let close_handle = handle.clone();
    let close_rt = rt.clone();

    tauri::Builder::default()
        .setup(move |app| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.navigate(nav_url.clone());
                let title = if lan_mode {
                    "ProjectDesign Studio (Wi-Fi LAN)"
                } else {
                    "ProjectDesign Studio"
                };
                let _ = win.set_title(title);
            } else {
                let _ = tauri::WebviewWindowBuilder::new(
                    app,
                    "main",
                    WebviewUrl::External(nav_url.clone()),
                )
                .title("ProjectDesign Studio")
                .inner_size(1500.0, 940.0)
                .min_inner_size(1024.0, 680.0)
                .build();
            }
            Ok(())
        })
        .on_window_event(move |_window, event| {
            if let WindowEvent::Destroyed = event {
                let h = close_handle.clone();
                close_rt.block_on(async move {
                    h.shutdown().await;
                });
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running ProjectDesign Studio (Tauri)");
}
