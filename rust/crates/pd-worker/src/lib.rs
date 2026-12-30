//! Lifecycle supervisor for the optional loopback-only Python AI-worker sidecar.

use pd_core::{AppConfig, WorkerMode, WorkerState, WorkerStatus};
use reqwest::Client;
use std::net::TcpListener;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock};
use uuid::Uuid;

#[cfg(windows)]
mod job_object;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("AI-worker is disabled in current configuration")]
    Disabled,
    #[error("AI-worker script not found: {0}")]
    MissingScript(String),
    #[error("Failed to reserve free loopback port: {0}")]
    PortBind(#[source] std::io::Error),
    #[error("Failed to spawn Python AI-worker: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("AI-worker failed to become ready within {timeout_s}s: {detail}")]
    StartupTimeout { timeout_s: u64, detail: String },
    #[error("External AI-worker URL is not configured")]
    MissingExternalUrl,
}

struct ManagedProcess {
    child: Child,
    url: String,
    token: String,
    pid: Option<u32>,
    #[cfg(windows)]
    _job: Option<job_object::JobObject>,
}

struct Inner {
    config: AppConfig,
    http: Client,
    state: RwLock<WorkerState>,
    last_error: RwLock<Option<String>>,
    proc: Mutex<Option<ManagedProcess>>,
    /// Serializes concurrent startup calls so only one sidecar process is spawned.
    start_lock: Mutex<()>,
}

/// Thread-safe handle managing the optional Python AI-worker process.
#[derive(Clone)]
pub struct WorkerSupervisor {
    inner: Arc<Inner>,
}

impl WorkerSupervisor {
    pub fn new(config: AppConfig, http: Client) -> Self {
        let initial_state = match config.worker_mode {
            WorkerMode::Disabled => WorkerState::Disabled,
            WorkerMode::External => {
                if config.external_worker_url.is_some() {
                    WorkerState::Ready
                } else {
                    WorkerState::Error("external_worker_url not configured".to_string())
                }
            }
            WorkerMode::Managed => {
                if config.paths.ai_worker_script.is_file() {
                    WorkerState::Stopped
                } else {
                    WorkerState::Missing(config.paths.ai_worker_script.display().to_string())
                }
            }
        };

        Self {
            inner: Arc::new(Inner {
                config,
                http,
                state: RwLock::new(initial_state),
                last_error: RwLock::new(None),
                proc: Mutex::new(None),
                start_lock: Mutex::new(()),
            }),
        }
    }

    pub fn mode(&self) -> WorkerMode {
        self.inner.config.worker_mode
    }

    /// Returns a snapshot of the worker lifecycle status suitable for `/api/health`.
    pub async fn status(&self) -> WorkerStatus {
        let state = self.inner.state.read().await.clone();
        let last_error = self.inner.last_error.read().await.clone();
        let (url, pid) = match self.inner.config.worker_mode {
            WorkerMode::Disabled => (None, None),
            WorkerMode::External => (self.inner.config.external_worker_url.clone(), None),
            WorkerMode::Managed => {
                let guard = self.inner.proc.lock().await;
                match guard.as_ref() {
                    Some(p) => (Some(p.url.clone()), p.pid),
                    None => (None, None),
                }
            }
        };

        WorkerStatus {
            mode: self.inner.config.worker_mode,
            state,
            url,
            pid,
            last_error,
        }
    }

    /// Returns `(base_url, optional_token)` if the worker is already ready, without spawning.
    pub async fn active_endpoint(&self) -> Option<(String, Option<String>)> {
        match self.inner.config.worker_mode {
            WorkerMode::Disabled => None,
            WorkerMode::External => self
                .inner
                .config
                .external_worker_url
                .as_ref()
                .map(|u| (u.trim_end_matches('/').to_string(), self.inner.config.external_worker_token.clone())),
            WorkerMode::Managed => {
                let guard = self.inner.proc.lock().await;
                guard.as_ref().map(|p| (p.url.clone(), Some(p.token.clone())))
            }
        }
    }

    /// Lazily spawns the Python AI-worker if needed and waits until `/api/health` responds.
    pub async fn ensure_started(&self) -> Result<(String, Option<String>), WorkerError> {
        match self.inner.config.worker_mode {
            WorkerMode::Disabled => return Err(WorkerError::Disabled),
            WorkerMode::External => {
                let url = self
                    .inner
                    .config
                    .external_worker_url
                    .as_deref()
                    .map(|u| u.trim_end_matches('/').to_string())
                    .ok_or(WorkerError::MissingExternalUrl)?;
                return Ok((url, self.inner.config.external_worker_token.clone()));
            }
            WorkerMode::Managed => {}
        }

        let _start_guard = self.inner.start_lock.lock().await;

        // Check whether an existing child is still alive.
        {
            let mut proc_guard = self.inner.proc.lock().await;
            if let Some(p) = proc_guard.as_mut() {
                match p.child.try_wait() {
                    Ok(None) => {
                        return Ok((p.url.clone(), Some(p.token.clone())));
                    }
                    Ok(Some(exit)) => {
                        tracing::warn!(?exit, "Managed AI-worker exited unexpectedly; restarting");
                        *proc_guard = None;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Failed checking AI-worker status; restarting");
                        *proc_guard = None;
                    }
                }
            }
        }

        let script = &self.inner.config.paths.ai_worker_script;
        if !script.is_file() {
            let msg = script.display().to_string();
            *self.inner.state.write().await = WorkerState::Missing(msg.clone());
            *self.inner.last_error.write().await = Some(format!("Missing script: {msg}"));
            return Err(WorkerError::MissingScript(msg));
        }

        let port = pick_free_loopback_port().map_err(WorkerError::PortBind)?;
        let token = generate_worker_token();
        let url = format!("http://127.0.0.1:{port}");

        *self.inner.state.write().await = WorkerState::Starting;
        *self.inner.last_error.write().await = None;

        tracing::info!(
            python = %self.inner.config.python_exe,
            script = %script.display(),
            url = %url,
            "Spawning loopback Python AI-worker"
        );

        let child = spawn_python_worker(
            &self.inner.config.python_exe,
            script,
            &self.inner.config.paths.app_dir,
            port,
            &token,
        )
        .map_err(|err| {
            let msg = err.to_string();
            if let Ok(mut s) = self.inner.state.try_write() {
                *s = WorkerState::Error(msg.clone());
            }
            if let Ok(mut e) = self.inner.last_error.try_write() {
                *e = Some(msg);
            }
            WorkerError::Spawn(err)
        })?;

        let pid = child.id();

        #[cfg(windows)]
        let job = match pid {
            Some(pid) => match job_object::JobObject::new_kill_on_close() {
                Ok(job) => {
                    if let Err(err) = job.assign_process_id(pid) {
                        tracing::warn!(pid, error = %err, "Failed assigning AI-worker to Windows Job Object");
                        None
                    } else {
                        Some(job)
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Failed creating Windows Job Object");
                    None
                }
            },
            None => None,
        };

        {
            let mut proc_guard = self.inner.proc.lock().await;
            *proc_guard = Some(ManagedProcess {
                child,
                url: url.clone(),
                token: token.clone(),
                pid,
                #[cfg(windows)]
                _job: job,
            });
        }

        match wait_for_health(&self.inner.http, &url, Duration::from_secs(45)).await {
            Ok(()) => {
                *self.inner.state.write().await = WorkerState::Ready;
                tracing::info!(url = %url, ?pid, "Python AI-worker is ready");
                Ok((url, Some(token)))
            }
            Err(detail) => {
                *self.inner.state.write().await = WorkerState::Error(detail.clone());
                *self.inner.last_error.write().await = Some(detail.clone());
                self.shutdown().await;
                Err(WorkerError::StartupTimeout {
                    timeout_s: 45,
                    detail,
                })
            }
        }
    }

    /// Gracefully stops the managed Python AI-worker via `/internal/shutdown`, then kills if needed.
    pub async fn shutdown(&self) {
        if self.inner.config.worker_mode != WorkerMode::Managed {
            return;
        }

        let maybe_proc = self.inner.proc.lock().await.take();
        let Some(mut p) = maybe_proc else {
            return;
        };

        let shutdown_url = format!("{}/internal/shutdown", p.url);
        let _ = self
            .inner
            .http
            .post(&shutdown_url)
            .header("X-Worker-Token", &p.token)
            .timeout(Duration::from_secs(2))
            .send()
            .await;

        let exited_gracefully = tokio::time::timeout(Duration::from_secs(4), p.child.wait())
            .await
            .is_ok();

        if !exited_gracefully {
            tracing::warn!(pid = ?p.pid, "AI-worker did not exit gracefully; terminating");
            let _ = p.child.kill().await;
            let _ = p.child.wait().await;
        }

        *self.inner.state.write().await = WorkerState::Stopped;
        tracing::info!(pid = ?p.pid, "Python AI-worker stopped");
    }
}

/// Reserves a currently free ephemeral port on `127.0.0.1`.
pub fn pick_free_loopback_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// Generates a random per-launch shared secret for loopback Rust -> Python requests.
pub fn generate_worker_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn spawn_python_worker(
    python_exe: &str,
    script_path: &Path,
    working_dir: &Path,
    port: u16,
    token: &str,
) -> std::io::Result<Child> {
    let mut cmd = Command::new(python_exe);
    cmd.arg(script_path)
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .current_dir(working_dir)
        .env("TQDM_DISABLE", "1")
        .env("HF_HUB_DISABLE_PROGRESS_BARS", "1")
        .env("PYTHONUNBUFFERED", "1")
        .env("PROJECTDESIGN_HOST", "127.0.0.1")
        .env("PROJECTDESIGN_PORT", port.to_string())
        .env("PROJECTDESIGN_WORKER_TOKEN", token)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.spawn()
}

async fn wait_for_health(http: &Client, base_url: &str, timeout: Duration) -> Result<(), String> {
    let health_url = format!("{base_url}/api/health");
    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("no response yet");

    while Instant::now() < deadline {
        match http
            .get(&health_url)
            .timeout(Duration::from_millis(800))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => last_err = format!("HTTP {}", resp.status()),
            Err(err) => last_err = err.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(180)).await;
    }

    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pd_core::AppPaths;
    use std::path::PathBuf;

    #[test]
    fn free_loopback_port_is_nonzero() {
        let port = pick_free_loopback_port().expect("bind ephemeral port");
        assert!(port > 0);
    }

    #[test]
    fn worker_token_is_unique_and_long() {
        let a = generate_worker_token();
        let b = generate_worker_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[tokio::test]
    async fn disabled_worker_reports_disabled_and_errors_on_start() {
        let mut cfg = AppConfig::new(AppPaths::resolve(Some(PathBuf::from("C:/nonexistent"))));
        cfg.worker_mode = WorkerMode::Disabled;
        let sup = WorkerSupervisor::new(cfg, Client::new());

        let status = sup.status().await;
        assert_eq!(status.state, WorkerState::Disabled);
        assert!(matches!(sup.ensure_started().await, Err(WorkerError::Disabled)));
    }
}
