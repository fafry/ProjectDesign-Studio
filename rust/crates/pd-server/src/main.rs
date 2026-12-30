use clap::Parser;
use pd_core::{AppConfig, AppPaths, WorkerMode};
use pd_server::{bind_and_build_router, serve};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "pd-server",
    version,
    about = "ProjectDesign Studio Rust Core Server (Stage 1 hybrid proxy)"
)]
struct Cli {
    /// Bind host (ignored when --lan is passed).
    #[arg(long, env = "PROJECTDESIGN_HOST", default_value = "127.0.0.1")]
    host: String,

    /// Preferred listen port (falls back to an ephemeral port if already in use).
    #[arg(long, env = "PROJECTDESIGN_PORT", default_value_t = 8765)]
    port: u16,

    /// Listen on 0.0.0.0 so Android Capacitor clients can connect over Wi-Fi LAN.
    #[arg(long, env = "PROJECTDESIGN_LAN")]
    lan: bool,

    /// Optional shared token required via X-API-Token header for non-loopback requests.
    #[arg(long, env = "PROJECTDESIGN_API_TOKEN")]
    api_token: Option<String>,

    /// Explicit repository root containing `ProjectDesign App/`.
    #[arg(long)]
    repo_root: Option<PathBuf>,

    /// Python executable used to launch `backend/ai_worker.py`.
    #[arg(long, env = "PROJECTDESIGN_PYTHON", default_value = "python")]
    python: String,

    /// External already-running AI-worker URL (disables spawning a managed child process).
    #[arg(long)]
    worker_url: Option<String>,

    /// Optional token sent as X-Worker-Token to --worker-url.
    #[arg(long)]
    worker_token: Option<String>,

    /// Disable the local Python AI-worker entirely (3D editor / static mode).
    #[arg(long)]
    no_worker: bool,

    /// Spawn the Python AI-worker eagerly at startup instead of on the first proxied request.
    #[arg(long)]
    eager_worker: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let paths = AppPaths::resolve(cli.repo_root);
    let mut cfg = AppConfig::new(paths);
    cfg.host = cli.host;
    cfg.port = cli.port;
    cfg.lan_mode = cli.lan;
    cfg.api_token = cli.api_token.filter(|s| !s.trim().is_empty());
    cfg.python_exe = cli.python;
    cfg.eager_start_worker = cli.eager_worker;

    if cli.no_worker {
        cfg.worker_mode = WorkerMode::Disabled;
    } else if let Some(url) = cli.worker_url {
        cfg.worker_mode = WorkerMode::External;
        cfg.external_worker_url = Some(url);
        cfg.external_worker_token = cli.worker_token;
    } else {
        cfg.worker_mode = WorkerMode::Managed;
    }

    let (listener, router, handle) = bind_and_build_router(cfg.clone()).await?;
    tracing::info!(
        url = %handle.local_url(),
        lan_mode = cfg.lan_mode,
        lan_auth = cfg.lan_auth_enabled(),
        worker_mode = ?cfg.worker_mode,
        frontend = %cfg.paths.frontend_dir.display(),
        "ProjectDesign Studio Rust Core Server listening"
    );

    if cfg.lan_mode {
        for url in handle.lan_urls() {
            tracing::info!(lan_url = %url, "Android Wi-Fi LAN endpoint");
        }
    }

    serve(listener, router, handle).await
}
