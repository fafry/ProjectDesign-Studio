//! Shared configuration, paths, security helpers, catalog data, seeds, sessions, and ops journal.

pub mod catalog;
pub mod layout;
pub mod ops_journal;
pub mod projects;
pub mod seeds;
pub mod session_store;

use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

/// How the Rust server connects to the optional Python AI-worker sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerMode {
    /// Rust spawns and supervises a loopback-only Python process on demand.
    Managed,
    /// Proxy to an already running loopback/local AI-worker URL (dev/testing).
    External,
    /// Pure Rust mode with no local Python AI-worker (3D editor / external APIs only).
    Disabled,
}

/// Live lifecycle state of the Python AI-worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
pub enum WorkerState {
    Disabled,
    Stopped,
    Starting,
    Ready,
    Missing(String),
    Error(String),
}

/// Snapshot returned inside `/api/health` and internal diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerStatus {
    pub mode: WorkerMode,
    pub state: WorkerState,
    pub url: Option<String>,
    pub pid: Option<u32>,
    pub last_error: Option<String>,
}

/// Resolved filesystem layout matching the existing Python app (`ProjectDesign App/`).
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub repo_root: PathBuf,
    pub app_dir: PathBuf,
    pub frontend_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub models_dir: PathBuf,
    pub hq_models_dir: PathBuf,
    pub hq_textures_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub data_dir: PathBuf,
    pub media_root: PathBuf,
    pub projects_root: PathBuf,
    pub saved_seeds_file: PathBuf,
    pub default_export_root: PathBuf,
    pub ai_worker_script: PathBuf,
}

impl AppPaths {
    /// Resolves all project paths starting from an explicit repo root or auto-discovery.
    pub fn resolve(explicit_repo_root: Option<PathBuf>) -> Self {
        let repo_root = explicit_repo_root.unwrap_or_else(discover_repo_root);
        let app_dir = repo_root.join("ProjectDesign App");
        let frontend_dir = app_dir.join("frontend");
        let assets_dir = frontend_dir.join("assets");
        let models_dir = frontend_dir.join("models");
        let hq_assets_dir = app_dir.join("assets_hq");
        let hq_models_dir = hq_assets_dir.join("models");
        let hq_textures_dir = hq_assets_dir.join("textures");
        let logs_dir = default_logs_dir(&app_dir);
        let data_dir = default_data_dir(&app_dir);
        let (media_root, projects_root, saved_seeds_file, default_export_root) =
            if cfg!(debug_assertions) {
                (
                    app_dir.join("runtime_media"),
                    app_dir.join("saved_projects"),
                    repo_root.join("saved_seeds.json"),
                    repo_root.join("Project_Results"),
                )
            } else {
                (
                    data_dir.join("runtime_media"),
                    data_dir.join("saved_projects"),
                    data_dir.join("saved_seeds.json"),
                    data_dir.join("Project_Results"),
                )
            };
        let ai_worker_script = app_dir.join("backend").join("ai_worker.py");

        Self {
            repo_root,
            app_dir,
            frontend_dir,
            assets_dir,
            models_dir,
            hq_models_dir,
            hq_textures_dir,
            logs_dir,
            data_dir,
            media_root,
            projects_root,
            saved_seeds_file,
            default_export_root,
            ai_worker_script,
        }
    }
}

/// Runtime configuration for `pd-server` and `pd-tauri`.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub lan_mode: bool,
    /// Optional token required on non-loopback requests via `X-API-Token`.
    pub api_token: Option<String>,
    pub worker_mode: WorkerMode,
    pub external_worker_url: Option<String>,
    pub external_worker_token: Option<String>,
    pub python_exe: String,
    /// When true, spawn the Python sidecar eagerly at server boot (Stage 1 proxy default).
    pub eager_start_worker: bool,
    pub paths: AppPaths,
}

impl AppConfig {
    pub fn new(paths: AppPaths) -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8765,
            lan_mode: false,
            api_token: None,
            worker_mode: WorkerMode::Managed,
            external_worker_url: None,
            external_worker_token: None,
            python_exe: default_python_exe(),
            eager_start_worker: false,
            paths,
        }
    }

    pub fn bind_addr_string(&self) -> String {
        let host = if self.lan_mode {
            "0.0.0.0"
        } else {
            self.host.as_str()
        };
        format!("{host}:{}", self.port)
    }

    pub fn local_url(&self) -> String {
        let host = if self.host == "0.0.0.0" || self.lan_mode {
            "127.0.0.1"
        } else {
            self.host.as_str()
        };
        format!("http://{host}:{}", self.port)
    }

    pub fn lan_auth_enabled(&self) -> bool {
        self.api_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
    }
}

/// Returns true if `ip` refers to the local machine (handling IPv4-mapped IPv6).
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Constant-time comparison for API/worker tokens.
pub fn constant_time_token_eq(expected: &str, provided: &str) -> bool {
    let e = expected.as_bytes();
    let p = provided.as_bytes();
    if e.len() != p.len() {
        return false;
    }
    bool::from(e.ct_eq(p))
}

/// Walks upward from cwd and executable dir to find the repo root containing `ProjectDesign App/`.
fn discover_repo_root() -> PathBuf {
    let candidates = [
        std::env::current_dir().ok(),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf)),
    ];

    for start in candidates.into_iter().flatten() {
        for ancestor in start.ancestors() {
            if ancestor.join("ProjectDesign App").join("frontend").is_dir() {
                return ancestor.to_path_buf();
            }
        }
    }

    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn default_logs_dir(app_dir: &Path) -> PathBuf {
    if cfg!(debug_assertions) {
        app_dir.join("logs")
    } else if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local).join("ProjectDesignApp").join("logs")
    } else {
        app_dir.join("logs")
    }
}

fn default_data_dir(app_dir: &Path) -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("ProjectDesignApp");
        if !cfg!(debug_assertions) || p.is_dir() {
            return p;
        }
    }
    app_dir.to_path_buf()
}

fn default_python_exe() -> String {
    if let Ok(env_py) = std::env::var("PROJECTDESIGN_PYTHON") {
        if !env_py.trim().is_empty() {
            return env_py;
        }
    }
    "python".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn loopback_detection_covers_v4_v6_and_mapped() {
        assert!(is_loopback_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(is_loopback_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 5, 9))));
        assert!(is_loopback_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        let mapped_loopback = IpAddr::V6(Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped());
        assert!(is_loopback_ip(mapped_loopback));
        assert!(!is_loopback_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))));
        let mapped_lan = IpAddr::V6(Ipv4Addr::new(192, 168, 1, 10).to_ipv6_mapped());
        assert!(!is_loopback_ip(mapped_lan));
    }

    #[test]
    fn constant_time_token_check() {
        assert!(constant_time_token_eq("secret-123", "secret-123"));
        assert!(!constant_time_token_eq("secret-123", "secret-124"));
        assert!(!constant_time_token_eq("secret-123", "short"));
        assert!(!constant_time_token_eq("secret", ""));
    }

    #[test]
    fn bind_addr_respects_lan_mode() {
        let mut cfg = AppConfig::new(AppPaths::resolve(Some(PathBuf::from("C:/repo"))));
        cfg.port = 9000;
        assert_eq!(cfg.bind_addr_string(), "127.0.0.1:9000");
        cfg.lan_mode = true;
        assert_eq!(cfg.bind_addr_string(), "0.0.0.0:9000");
        assert_eq!(cfg.local_url(), "http://127.0.0.1:9000");
    }
}
