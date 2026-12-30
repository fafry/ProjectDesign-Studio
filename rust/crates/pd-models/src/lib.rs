//! Portable model cache (`HF_HOME`), local weight discovery, model/API profiles registry,
//! and lightweight external API connection checks.
//! Matches `modules/model_cache.py`, `modules/model_registry.py`, and `modules/external_api_engine.py`.

use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use uuid::Uuid;

const BUILTIN_MODELS_JSON: &str = include_str!("../data/builtin_models.json");
const DOWNLOAD_PRESETS_JSON: &str = include_str!("../data/download_presets.json");
const LEGACY_HF_CACHE_DIR: &str = r"D:\AI_Models\huggingface";
const MIN_LOCAL_WEIGHT_BYTES: u64 = 50 * 1024 * 1024; // 50 MiB

const VALID_PROVIDERS: &[&str] = &[
    "openai_compatible",
    "fal",
    "replicate",
    "a1111",
    "custom_http",
];

static STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn store_lock() -> &'static Mutex<()> {
    STORE_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProfile {
    pub id: String,
    pub name: String,
    #[serde(default = "default_kind_local")]
    pub kind: String,
    #[serde(default = "default_engine_arch")]
    pub engine_arch: String,
    #[serde(default)]
    pub model_path: String,
    #[serde(default)]
    pub source_type: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model_name: String,
    #[serde(default)]
    pub api_key: String,
}

fn default_kind_local() -> String {
    "local".to_string()
}
fn default_engine_arch() -> String {
    "sd15".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelStoreData {
    #[serde(default)]
    pub cache_dir: String,
    #[serde(default)]
    pub active_profile_id: String,
    #[serde(default)]
    pub scan_dirs: Vec<String>,
    #[serde(default)]
    pub profiles: Vec<ModelProfile>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveProfileInput {
    pub id: Option<String>,
    pub name: String,
    #[serde(default = "default_kind_local")]
    pub kind: String,
    #[serde(default = "default_engine_arch")]
    pub engine_arch: String,
    #[serde(default)]
    pub model_path: String,
    #[serde(default)]
    pub source_type: String,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model_name: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub set_active: bool,
}

fn default_provider() -> String {
    "openai_compatible".to_string()
}

#[derive(Debug, Clone)]
pub struct ModelRegistry {
    config_path: PathBuf,
    http: Client,
    dl_status: Arc<Mutex<Value>>,
    dl_cancel: Arc<AtomicBool>,
}

impl ModelRegistry {
    pub fn new(config_path: PathBuf, http: Client) -> Self {
        Self {
            config_path,
            http,
            dl_status: Arc::new(Mutex::new(idle_download_status())),
            dl_cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn download_status(&self) -> Value {
        self.dl_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn cancel_download(&self) -> Value {
        self.dl_cancel.store(true, Ordering::SeqCst);
        let mut st = self.dl_status.lock().unwrap_or_else(|e| e.into_inner());
        if st["active"].as_bool().unwrap_or(false) {
            st["phase"] = Value::String("Остановка загрузки...".to_string());
        }
        st.clone()
    }

    /// Starts an asynchronous Hugging Face preset download into `<cache_dir>/hub`.
    pub fn start_preset_download(&self, preset_id: &str) -> Result<Value, (u16, String)> {
        let presets_val: Value =
            serde_json::from_str(DOWNLOAD_PRESETS_JSON).unwrap_or_else(|_| json!({}));
        let preset = presets_val
            .get(preset_id)
            .cloned()
            .ok_or_else(|| (400, format!("Неизвестный набор моделей: {preset_id}")))?;

        let items = preset["items"].as_array().cloned().unwrap_or_default();
        let title = preset["title"].as_str().unwrap_or(preset_id).to_string();

        {
            let mut st = self.dl_status.lock().unwrap_or_else(|e| e.into_inner());
            if st["active"].as_bool().unwrap_or(false) {
                return Err((409, "Загрузка моделей уже выполняется".to_string()));
            }
            self.dl_cancel.store(false, Ordering::SeqCst);
            *st = json!({
                "active": true,
                "preset_id": preset_id,
                "phase": format!("Подготовка загрузки «{title}»..."),
                "done": 0,
                "total": items.len(),
                "percent": 2,
                "error": "",
                "finished_ok": false,
            });
        }

        let http = self.http.clone();
        let cache_dir = self.resolve_cache_dir();
        let hub_dir = cache_dir.join("hub");
        let status_arc = self.dl_status.clone();
        let cancel_arc = self.dl_cancel.clone();
        let pid = preset_id.to_string();

        tokio::spawn(async move {
            let total = items.len().max(1);
            let mut err_msg: Option<String> = None;
            let mut cancelled = false;

            for (idx, it) in items.iter().enumerate() {
                if cancel_arc.load(Ordering::SeqCst) {
                    cancelled = true;
                    break;
                }
                let label = it["label"].as_str().unwrap_or("model");
                let repo_id = it["repo_id"].as_str().unwrap_or("");
                {
                    let mut st = status_arc.lock().unwrap_or_else(|e| e.into_inner());
                    st["phase"] = Value::String(format!("Скачивание ({}/{total}): {label}", idx + 1));
                    st["done"] = json!(idx);
                    st["percent"] = json!(((100 * idx) / total).max(4));
                }

                let repo_dir = hub_dir.join(format!("models--{}", repo_id.replace('/', "--")));
                let _ = std::fs::create_dir_all(&repo_dir);

                let dl_res = if it["type"].as_str() == Some("file") {
                    let filename = it["filename"].as_str().unwrap_or("");
                    download_hf_file(&http, repo_id, filename, &repo_dir, &cancel_arc).await
                } else {
                    download_hf_repo_listing(&http, repo_id, &it["allow_patterns"], &repo_dir, &cancel_arc).await
                };

                if let Err(e) = dl_res {
                    if cancel_arc.load(Ordering::SeqCst) {
                        cancelled = true;
                    } else {
                        err_msg = Some(e);
                    }
                    break;
                }
            }

            let mut st = status_arc.lock().unwrap_or_else(|e| e.into_inner());
            if cancelled {
                st["active"] = json!(false);
                st["phase"] = json!("Загрузка отменена пользователем");
                st["error"] = json!("");
                st["finished_ok"] = json!(false);
            } else if let Some(e) = err_msg {
                st["active"] = json!(false);
                st["phase"] = json!("Ошибка загрузки");
                st["error"] = json!(e.chars().take(300).collect::<String>());
                st["finished_ok"] = json!(false);
            } else {
                *st = json!({
                    "active": false,
                    "preset_id": pid,
                    "phase": "Загрузка завершена",
                    "done": items.len(),
                    "total": items.len(),
                    "percent": 100,
                    "error": "",
                    "finished_ok": true,
                });
            }
        });

        Ok(self.download_status())
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn default_config_path(projects_root: &Path) -> PathBuf {
        if let Ok(env_cfg) = std::env::var("PROJECTDESIGN_MODEL_CONFIG") {
            let trimmed = env_cfg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        if cfg!(debug_assertions) {
            projects_root.join("_model_profiles.json")
        } else if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            PathBuf::from(local)
                .join("ProjectDesignApp")
                .join("model_profiles.json")
        } else {
            projects_root.join("_model_profiles.json")
        }
    }

    pub fn load_store(&self) -> ModelStoreData {
        let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let Ok(raw) = std::fs::read_to_string(&self.config_path) else {
            return ModelStoreData::default();
        };
        serde_json::from_str::<ModelStoreData>(&raw).unwrap_or_default()
    }

    pub fn save_store(&self, store: &ModelStoreData) -> std::io::Result<()> {
        let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = self.config_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let tmp = self.config_path.with_extension("json.tmp");
        let payload = serde_json::to_string_pretty(store).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, payload)?;
        std::fs::rename(&tmp, &self.config_path)
    }

    pub fn resolve_cache_dir(&self) -> PathBuf {
        let store = self.load_store();
        let mut candidates: Vec<PathBuf> = Vec::new();
        if !store.cache_dir.trim().is_empty() {
            candidates.push(PathBuf::from(store.cache_dir.trim()));
        }
        if let Ok(env_hf) = std::env::var("HF_HOME") {
            if !env_hf.trim().is_empty() {
                candidates.push(PathBuf::from(env_hf.trim()));
            }
        }
        if cfg!(windows) && Path::new(LEGACY_HF_CACHE_DIR).is_dir() {
            candidates.push(PathBuf::from(LEGACY_HF_CACHE_DIR));
        }
        candidates.push(default_portable_cache_dir());

        for c in &candidates {
            if std::fs::create_dir_all(c).is_ok() {
                return c.clone();
            }
        }
        candidates.last().cloned().unwrap_or_else(default_portable_cache_dir)
    }

    pub fn cache_dir_info(&self) -> Value {
        let cur = self.resolve_cache_dir();
        let hub = cur.join("hub");
        let saved = self.load_store().cache_dir;
        let is_custom = !saved.trim().is_empty()
            && normalize_path_cmp(Path::new(saved.trim())) == normalize_path_cmp(&cur);
        json!({
            "cache_dir": cur.display().to_string(),
            "hub_dir": hub.display().to_string(),
            "free_gb": 0.0,
            "total_gb": 0.0,
            "is_custom": is_custom,
            "config_path": self.config_path.display().to_string(),
        })
    }

    pub fn set_cache_dir(&self, raw_dir: &str) -> Result<Value, String> {
        let trimmed = raw_dir.trim();
        if trimmed.is_empty() {
            return Err("Путь к папке моделей не может быть пустым".to_string());
        }
        let target = PathBuf::from(trimmed);
        std::fs::create_dir_all(&target)
            .map_err(|e| format!("Нет доступа для записи в папку '{}': {e}", target.display()))?;
        let probe = target.join(".pd_write_probe");
        std::fs::write(&probe, b"ok")
            .map_err(|e| format!("Нет доступа для записи в папку '{}': {e}", target.display()))?;
        let _ = std::fs::remove_file(&probe);

        let canonical = std::fs::canonicalize(&target).unwrap_or(target);
        let mut store = self.load_store();
        store.cache_dir = canonical.display().to_string();
        self.save_store(&store)
            .map_err(|e| format!("Не удалось сохранить настройки: {e}"))?;
        Ok(self.cache_dir_info())
    }

    pub fn add_scan_dir(&self, raw_dir: &str) -> Result<PathBuf, String> {
        let trimmed = raw_dir.trim();
        if trimmed.is_empty() {
            return Err("Укажите путь к папке для поиска моделей".to_string());
        }
        let path = PathBuf::from(trimmed);
        if !path.is_dir() {
            return Err(format!("Папка не найдена: {}", path.display()));
        }
        let canon = std::fs::canonicalize(&path).unwrap_or(path);
        let mut store = self.load_store();
        let norm = normalize_path_cmp(&canon);
        if !store
            .scan_dirs
            .iter()
            .any(|d| normalize_path_cmp(Path::new(d)) == norm)
        {
            store.scan_dirs.push(canon.display().to_string());
            self.save_store(&store)
                .map_err(|e| format!("Не удалось сохранить список папок: {e}"))?;
        }
        Ok(canon)
    }

    pub fn discover_local_models(&self, extra_dirs: &[PathBuf]) -> Vec<Value> {
        let store = self.load_store();
        let cache_dir = self.resolve_cache_dir();
        let hub_dir = cache_dir.join("hub");
        let mut found = Vec::new();

        // 1. Inspect Hugging Face cache directories (`models--org--repo`).
        if let Ok(entries) = std::fs::read_dir(&hub_dir) {
            for ent in entries.flatten() {
                let path = ent.path();
                if !path.is_dir() {
                    continue;
                }
                let name = ent.file_name().to_string_lossy().to_string();
                let Some(repo_slug) = name.strip_prefix("models--") else {
                    continue;
                };
                let repo_id = repo_slug.replace("--", "/");
                let has_weights = dir_contains_extension(&path, &["safetensors", "ckpt", "bin", "pt"], 4);
                found.push(json!({
                    "id": format!("local_hf:{repo_id}"),
                    "name": if has_weights {
                        repo_id.clone()
                    } else {
                        format!("{repo_id} — Неполный кэш (нет весов)")
                    },
                    "model_path": path.display().to_string(),
                    "repo_id": repo_id,
                    "source_type": "hf_cache",
                    "engine_arch": detect_arch_from_name(&repo_slug.to_ascii_lowercase()),
                    "has_weights": has_weights,
                    "incomplete": !has_weights,
                }));
            }
        }

        // 2. Scan user folders for `.safetensors` / `.ckpt` (>= 50 MB) or Diffusers dirs.
        let mut dirs: Vec<PathBuf> = store.scan_dirs.iter().map(PathBuf::from).collect();
        dirs.extend(extra_dirs.iter().cloned());
        for d in dirs {
            if !d.is_dir() {
                continue;
            }
            if d.join("model_index.json").is_file() {
                let arch = detect_arch_from_index(&d.join("model_index.json"));
                found.push(json!({
                    "id": format!("local_dir:{}", d.display()),
                    "name": d.file_name().and_then(|s| s.to_str()).unwrap_or("Diffusers model"),
                    "model_path": d.display().to_string(),
                    "source_type": "diffusers_dir",
                    "engine_arch": arch,
                    "has_weights": true,
                    "incomplete": false,
                }));
            }
            if let Ok(entries) = std::fs::read_dir(&d) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if p.is_file() {
                        let ext = p
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_default();
                        if matches!(ext.as_str(), "safetensors" | "ckpt") {
                            let size = ent.metadata().map(|m| m.len()).unwrap_or(0);
                            if size >= MIN_LOCAL_WEIGHT_BYTES {
                                let name = p
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("model")
                                    .to_string();
                                found.push(json!({
                                    "id": format!("local_file:{}", p.display()),
                                    "name": name.clone(),
                                    "model_path": p.display().to_string(),
                                    "source_type": "single_file",
                                    "engine_arch": detect_arch_from_name(&name.to_ascii_lowercase()),
                                    "size_mb": ((size as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0,
                                    "has_weights": true,
                                    "incomplete": false,
                                }));
                            }
                        }
                    } else if p.is_dir() && p.join("model_index.json").is_file() {
                        let arch = detect_arch_from_index(&p.join("model_index.json"));
                        found.push(json!({
                            "id": format!("local_dir:{}", p.display()),
                            "name": p.file_name().and_then(|s| s.to_str()).unwrap_or("Diffusers model"),
                            "model_path": p.display().to_string(),
                            "source_type": "diffusers_dir",
                            "engine_arch": arch,
                            "has_weights": true,
                            "incomplete": false,
                        }));
                    }
                }
            }
        }

        found
    }

    pub fn upsert_profile(&self, input: SaveProfileInput) -> Result<Value, String> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err("Название профиля не может быть пустым".to_string());
        }
        let kind = input.kind.trim().to_ascii_lowercase();
        if !matches!(kind.as_str(), "local" | "api") {
            return Err(format!("Неизвестный тип профиля: {kind}"));
        }

        let mut store = self.load_store();
        let pid = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("prof_{}", &Uuid::new_v4().simple().to_string()[..8]));

        let existing_idx = store.profiles.iter().position(|p| p.id == pid);
        let existing = existing_idx.map(|i| store.profiles[i].clone());

        let mut profile = ModelProfile {
            id: pid.clone(),
            name: name.chars().take(80).collect(),
            kind: kind.clone(),
            engine_arch: input.engine_arch.trim().to_ascii_lowercase(),
            model_path: String::new(),
            source_type: String::new(),
            provider: String::new(),
            base_url: String::new(),
            model_name: String::new(),
            api_key: String::new(),
        };

        if kind == "local" {
            let mp = if !input.model_path.trim().is_empty() {
                input.model_path.trim().to_string()
            } else {
                existing.as_ref().map(|p| p.model_path.clone()).unwrap_or_default()
            };
            if mp.is_empty() {
                return Err("Укажите путь к файлу/папке модели или Hugging Face repo_id".to_string());
            }
            let st = if !input.source_type.trim().is_empty() {
                input.source_type.trim().to_string()
            } else {
                let low = mp.to_ascii_lowercase();
                if low.ends_with(".safetensors") || low.ends_with(".ckpt") {
                    "single_file".to_string()
                } else if Path::new(&mp).is_dir() {
                    "diffusers_dir".to_string()
                } else {
                    "hf_repo".to_string()
                }
            };
            profile.model_path = mp;
            profile.source_type = st;
        } else {
            let prov = input.provider.trim().to_ascii_lowercase();
            if !VALID_PROVIDERS.contains(&prov.as_str()) {
                return Err(format!("Неизвестный API-провайдер: {prov}"));
            }
            let api_key = match input.api_key {
                Some(ref k) if !k.trim().is_empty() => k.trim().to_string(),
                _ => existing.as_ref().map(|p| p.api_key.clone()).unwrap_or_default(),
            };
            profile.provider = prov;
            profile.base_url = input.base_url.trim().to_string();
            profile.model_name = input.model_name.trim().to_string();
            profile.api_key = api_key;
        }

        if let Some(i) = existing_idx {
            store.profiles[i] = profile.clone();
        } else {
            store.profiles.push(profile.clone());
        }
        if input.set_active {
            store.active_profile_id = pid;
        }

        self.save_store(&store)
            .map_err(|e| format!("Не удалось сохранить профиль: {e}"))?;
        Ok(public_profile(&profile))
    }

    pub fn delete_profile(&self, profile_id: &str) -> Result<bool, String> {
        let mut store = self.load_store();
        let before = store.profiles.len();
        store.profiles.retain(|p| p.id != profile_id);
        if store.profiles.len() == before {
            return Ok(false);
        }
        if store.active_profile_id == profile_id {
            store.active_profile_id.clear();
        }
        self.save_store(&store)
            .map_err(|e| format!("Не удалось обновить конфиг: {e}"))?;
        Ok(true)
    }

    pub fn set_active_profile(&self, profile_id: &str) -> Result<String, String> {
        let pid = profile_id.trim();
        let mut store = self.load_store();
        if !pid.is_empty()
            && !pid.starts_with("builtin:")
            && !store.profiles.iter().any(|p| p.id == pid)
        {
            return Err(format!("Профиль модели не найден: {pid}"));
        }
        store.active_profile_id = pid.to_string();
        self.save_store(&store)
            .map_err(|e| format!("Не удалось сохранить активный профиль: {e}"))?;
        Ok(pid.to_string())
    }

    pub fn public_catalog(&self) -> Value {
        let store = self.load_store();
        let cache_info = self.cache_dir_info();
        let hub_dir = PathBuf::from(cache_info["cache_dir"].as_str().unwrap_or("")).join("hub");
        let presets = preset_statuses(&hub_dir);
        let discovered = self.discover_local_models(&[]);
        let profiles_pub: Vec<Value> = store.profiles.iter().map(public_profile).collect();

        let sd15_installed = presets
            .iter()
            .find(|p| p["id"] == "sd15_core")
            .and_then(|p| p["installed"].as_bool())
            .unwrap_or(false);
        let has_complete_local = discovered
            .iter()
            .any(|d| d["has_weights"].as_bool().unwrap_or(false));
        let needs_setup = !sd15_installed && profiles_pub.is_empty() && !has_complete_local;

        let builtins: Value =
            serde_json::from_str(BUILTIN_MODELS_JSON).unwrap_or_else(|_| json!([]));

        json!({
            "builtins": builtins,
            "presets": presets,
            "discovered_local": discovered,
            "profiles": profiles_pub,
            "active_profile_id": store.active_profile_id,
            "scan_dirs": store.scan_dirs,
            "cache_dir_info": cache_info,
            "download_status": self.download_status(),
            "needs_setup": needs_setup,
        })
    }

    pub fn test_local_model(&self, model_path: &str) -> Result<Value, String> {
        let mp = model_path.trim();
        if mp.is_empty() {
            return Err("Укажите путь к модели или Hugging Face repo_id".to_string());
        }
        let path = Path::new(mp);
        let low = mp.to_ascii_lowercase();
        if path.is_file() && (low.ends_with(".safetensors") || low.ends_with(".ckpt")) {
            let mb = std::fs::metadata(path)
                .map(|m| (m.len() as f64 / (1024.0 * 1024.0) * 10.0).round() / 10.0)
                .unwrap_or(0.0);
            return Ok(json!({ "ok": true, "message": format!("Файл модели найден ({mb} МБ)") }));
        }
        if path.is_dir() && path.join("model_index.json").is_file() {
            return Ok(json!({ "ok": true, "message": "Папка Diffusers валидна (найден model_index.json)" }));
        }
        if mp.contains('/') && !path.exists() {
            return Ok(json!({
                "ok": true,
                "message": format!("Похоже на Hugging Face repo_id: {mp} (скачается при первом запуске)")
            }));
        }
        Ok(json!({
            "ok": false,
            "message": "Путь не найден или не является .safetensors / .ckpt / Diffusers-папкой"
        }))
    }

    pub async fn test_api_connection(
        &self,
        provider: &str,
        base_url: &str,
        api_key: &str,
        profile_id: Option<&str>,
    ) -> Value {
        let prov = provider.trim().to_ascii_lowercase();
        let mut key = api_key.trim().to_string();
        if key.is_empty() {
            if let Some(pid) = profile_id {
                if let Some(p) = self.load_store().profiles.into_iter().find(|p| p.id == pid) {
                    key = p.api_key;
                }
            }
        }

        let default_url = match prov.as_str() {
            "openai_compatible" => "https://api.openai.com/v1",
            "fal" => "https://fal.run/fal-ai/flux-pro/kontext",
            "replicate" => "https://api.replicate.com/v1",
            "a1111" => "http://127.0.0.1:7860",
            _ => "",
        };
        let clean = base_url.trim().trim_end_matches('/');
        let chosen = if clean.is_empty() { default_url } else { clean };
        if !(chosen.starts_with("http://") || chosen.starts_with("https://")) {
            return json!({
                "ok": false,
                "status_code": Value::Null,
                "message": format!("Некорректный URL (ожидается http:// или https://): {chosen}")
            });
        }

        let check_url = match prov.as_str() {
            "a1111" => format!("{chosen}/sdapi/v1/sd-models"),
            "openai_compatible" => format!("{chosen}/models"),
            "replicate" => format!("{chosen}/account"),
            _ => chosen.to_string(),
        };

        let mut req = self.http.get(&check_url).timeout(Duration::from_secs(8));
        if !key.is_empty() {
            req = match prov.as_str() {
                "fal" => req.header("Authorization", format!("Key {key}")),
                _ => req.header("Authorization", format!("Bearer {key}")),
            };
        }

        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let ok = resp.status().is_success() || (prov == "fal" && code != 401 && code != 403);
                json!({
                    "ok": ok,
                    "status_code": code,
                    "message": if ok {
                        format!("Соединение успешно (HTTP {code})")
                    } else {
                        format!("HTTP {code}: проверьте URL и API-ключ")
                    }
                })
            }
            Err(err) => {
                let mut msg = err.to_string();
                if key.len() >= 4 {
                    msg = msg.replace(&key, "***");
                }
                json!({
                    "ok": false,
                    "status_code": Value::Null,
                    "message": msg.chars().take(400).collect::<String>(),
                })
            }
        }
    }
}

/// Masks an API key so secrets never leave the backend in plain text.
pub fn mask_api_key(key: &str) -> String {
    let raw = key.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw.chars().count() < 10 {
        return "***".to_string();
    }
    let prefix: String = raw.chars().take(3).collect();
    let suffix: String = raw
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{prefix}...{suffix}")
}

fn public_profile(p: &ModelProfile) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "kind": p.kind,
        "engine_arch": p.engine_arch,
        "model_path": p.model_path,
        "source_type": p.source_type,
        "provider": p.provider,
        "base_url": p.base_url,
        "model_name": p.model_name,
        "has_api_key": !p.api_key.trim().is_empty(),
        "api_key_masked": mask_api_key(&p.api_key),
    })
}

fn preset_statuses(hub_dir: &Path) -> Vec<Value> {
    let presets_val: Value =
        serde_json::from_str(DOWNLOAD_PRESETS_JSON).unwrap_or_else(|_| json!({}));
    let Some(map) = presets_val.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for preset in map.values() {
        let mut items_out = Vec::new();
        let mut cached_count = 0usize;
        let items = preset["items"].as_array().cloned().unwrap_or_default();
        for it in &items {
            let repo_id = it["repo_id"].as_str().unwrap_or("");
            let repo_dir = hub_dir.join(format!("models--{}", repo_id.replace('/', "--")));
            let ok = repo_dir.is_dir() && dir_contains_extension(&repo_dir, &["safetensors", "bin", "pt"], 4);
            if ok {
                cached_count += 1;
            }
            items_out.push(json!({
                "label": it["label"],
                "repo_id": repo_id,
                "cached": ok,
            }));
        }
        let total = items_out.len();
        out.push(json!({
            "id": preset["id"],
            "title": preset["title"],
            "description": preset["description"],
            "approx_gb": preset["approx_gb"],
            "recommended": preset["recommended"],
            "cached_count": cached_count,
            "total_count": total,
            "installed": total > 0 && cached_count == total,
            "items": items_out,
        }));
    }
    out
}

fn idle_download_status() -> Value {
    json!({
        "active": false,
        "preset_id": "",
        "phase": "",
        "done": 0,
        "total": 0,
        "percent": 0,
        "error": "",
        "finished_ok": false,
    })
}

async fn download_hf_file(
    http: &Client,
    repo_id: &str,
    filename: &str,
    repo_dir: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let url = format!("https://huggingface.co/{repo_id}/resolve/main/{filename}");
    let target = repo_dir.join("snapshots").join("main").join(filename);
    if target.is_file() {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let resp = http
        .get(&url)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} for {repo_id}/{filename}", resp.status()));
    }
    let tmp = target.with_extension("part");
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| e.to_string())?;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err("cancelled".to_string());
        }
        let bytes = chunk.map_err(|e| e.to_string())?;
        tokio::io::AsyncWriteExt::write_all(&mut file, &bytes)
            .await
            .map_err(|e| e.to_string())?;
    }
    tokio::fs::rename(&tmp, &target)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

async fn download_hf_repo_listing(
    http: &Client,
    repo_id: &str,
    allow_patterns: &Value,
    repo_dir: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let api_url = format!("https://huggingface.co/api/models/{repo_id}");
    let resp = http
        .get(&api_url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HF API HTTP {} for {repo_id}", resp.status()));
    }
    let meta: Value = resp.json().await.map_err(|e| e.to_string())?;
    let siblings = meta["siblings"].as_array().cloned().unwrap_or_default();
    let patterns: Vec<String> = allow_patterns
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    for sib in siblings {
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
        let Some(rname) = sib["rfilename"].as_str() else {
            continue;
        };
        if !patterns.is_empty() && !patterns.iter().any(|p| glob_prefix_match(p, rname)) {
            continue;
        }
        // Skip unrelated giant formats when downloading full Diffusers snapshots
        if patterns.is_empty()
            && (rname.ends_with(".ckpt")
                || rname.ends_with(".onnx")
                || rname.ends_with(".msgpack")
                || rname.ends_with(".h5"))
        {
            continue;
        }
        download_hf_file(http, repo_id, rname, repo_dir, cancel).await?;
    }
    Ok(())
}

fn glob_prefix_match(pattern: &str, name: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        name.starts_with(prefix)
    } else {
        pattern == name
    }
}

fn default_portable_cache_dir() -> PathBuf {
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("ProjectDesignApp").join("models_cache");
        }
    }
    PathBuf::from(".projectdesign").join("models_cache")
}

fn normalize_path_cmp(path: &Path) -> String {
    let s = path.display().to_string();
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn detect_arch_from_name(low: &str) -> &'static str {
    if ["sdxl", "xl", "juggernaut", "realvis", "pony", "flux"]
        .iter()
        .any(|t| low.contains(t))
    {
        "sdxl"
    } else {
        "sd15"
    }
}

fn detect_arch_from_index(index_path: &Path) -> &'static str {
    if let Ok(raw) = std::fs::read_to_string(index_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let cls = val["_class_name"].as_str().unwrap_or("").to_ascii_lowercase();
            if cls.contains("xl") || val.get("text_encoder_2").is_some() {
                return "sdxl";
            }
        }
    }
    "sd15"
}

fn dir_contains_extension(dir: &Path, exts: &[&str], depth: usize) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_file() {
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                let low = ext.to_ascii_lowercase();
                if exts.iter().any(|e| *e == low) {
                    return true;
                }
            }
        } else if p.is_dir() && depth > 0 && dir_contains_extension(&p, exts, depth - 1) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_masking_matches_python() {
        assert_eq!(mask_api_key(""), "");
        assert_eq!(mask_api_key("short"), "***");
        assert_eq!(mask_api_key("sk-1234567890abcd"), "sk-...abcd");
    }

    #[test]
    fn profile_crud_and_secret_masking() {
        let tmp = std::env::temp_dir().join(format!("pd_models_test_{}", Uuid::new_v4()));
        let cfg = tmp.join("model_profiles.json");
        let reg = ModelRegistry::new(cfg.clone(), Client::new());

        let created = reg
            .upsert_profile(SaveProfileInput {
                id: None,
                name: "My OpenAI".into(),
                kind: "api".into(),
                engine_arch: "sd15".into(),
                model_path: String::new(),
                source_type: String::new(),
                provider: "openai_compatible".into(),
                base_url: "https://api.openai.com/v1".into(),
                model_name: "gpt-image-1".into(),
                api_key: Some("sk-verysecret1234".into()),
                set_active: true,
            })
            .unwrap();

        assert_eq!(created["has_api_key"], true);
        assert_eq!(created["api_key_masked"], "sk-...1234");
        assert!(created.get("api_key").is_none());

        let pid = created["id"].as_str().unwrap().to_string();
        assert_eq!(reg.public_catalog()["active_profile_id"], pid);
        assert!(reg.delete_profile(&pid).unwrap());
        assert_eq!(reg.public_catalog()["active_profile_id"], "");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn incomplete_hf_cache_detected() {
        let tmp = std::env::temp_dir().join(format!("pd_models_hf_{}", Uuid::new_v4()));
        let cache = tmp.join("cache");
        let incomplete_repo = cache.join("hub").join("models--org--empty-model");
        std::fs::create_dir_all(&incomplete_repo).unwrap();
        let reg = ModelRegistry::new(tmp.join("profiles.json"), Client::new());
        reg.set_cache_dir(cache.to_str().unwrap()).unwrap();

        let found = reg.discover_local_models(&[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["incomplete"], true);
        assert_eq!(found[0]["has_weights"], false);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
