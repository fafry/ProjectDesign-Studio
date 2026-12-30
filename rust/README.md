# ProjectDesign Studio — Rust Hybrid Core (`rust/`)

Гибридная версия на **Tauri 2 + Rust (`axum`)** с сохранением оригинального Web/`Three.js` интерфейса (`54 .glb`-модели) и опционального loopback-only Python AI-worker для локального CUDA-инференса (`SD 1.5` / `ControlNet` / `IP-Adapter` / `SDXL` / `LaMa` / `OWL-ViT` / `Depth-Anything-V2` / `TripoSR` / `VGGT-1B`).

Релизный бинарник `pd-tauri.exe` весит **~16,6 МБ** (вместо **1,59 ГиБ** прежнего установщика `PyInstaller` + `PyTorch` + CUDA 12).

## Крейты

- **`pd-core`** — конфигурация, пути, loopback/LAN безопасность (`X-API-Token` constant-time), встроенные стили/пресеты/SVG-памятка, каталог мебели (54 позиции), сиды (`saved_seeds.json`), `ops_journal`, `session_store`, `projects` (`saved_projects/`), `undo`.
- **`pd-models`** — портативный `HF_HOME` / `model_profiles.json`, автопоиск локальных весов и неполных кэшей, CRUD профилей с маскированием ключей (`sk-...1234`), проверка API/путей, фоновый загрузчик пресетов с Hugging Face.
- **`pd-media`** — чистый Rust: 2D-чертёж (`2300×1560` PNG), презентационный коллаж (`1920×1280` PNG), многостраничный PDF 1.4 с кириллицей, ZIP-архив диагностики (`logs/export.zip`), CSV с защитой от formula injection и полный ZIP-пакет (`download-design`).
- **`pd-worker`** — супервизор loopback-only Python AI-worker (`ProjectDesign App/backend/ai_worker.py`): свободный порт `127.0.0.1:0`, случайный `X-Worker-Token`, `CREATE_NO_WINDOW`, `TQDM_DISABLE=1`, Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), ленивый запуск и graceful shutdown через `/internal/shutdown`.
- **`pd-server`** — `axum 0.8` сервер: статика/`Three.js`/54 `.glb`, `/hq-models/{filename}` с fallback, нативные `/api/health` (включая мгновенный probe `nvidia-smi` при остановленном worker-е), `/api/network-info`, LAN-авторизация `X-API-Token`, нативные диалоги (`rfd`, `explorer.exe`), прозрачный прокси для AI-роутов.
- **`pd-tauri`** — нативная оболочка **Tauri 2** (Edge WebView2).
- **`contracts/routes_manifest.json`** — AST-карта всех 80 маршрутов из `ProjectDesign App/backend/main.py`.

## Проверка и сборка (Windows MSVC)

```powershell
cd rust
cargo clippy --workspace --all-targets -- -D warnings
cargo test
cargo build -p pd-tauri --release
```

## Запуск

```powershell
# Гибридный режим (Rust + оригинальный UI/3D-студия + CUDA AI-worker)
$env:PROJECTDESIGN_PYTHON = "D:\ProjectDesign-AI-Worker\venv\Scripts\python.exe"
$env:HF_HOME = "D:\AI_Models\huggingface"
.\target\release\pd-tauri.exe

# Лёгкий режим без Python (3D-студия, проекты, смета, 2D-чертёж, коллаж, PDF, ZIP/CSV, менеджер моделей)
.\target\release\pd-tauri.exe --no-worker

# Pre-warm Python AI-worker сразу при старте
.\target\release\pd-tauri.exe --eager-worker

# Wi-Fi LAN для Android Capacitor клиента с токеном
$env:PROJECTDESIGN_API_TOKEN = "your-secret-token"
.\target\release\pd-tauri.exe --lan
```

## Форк и авторство

Основано на [Treon96/ProjectDesign-Studio](https://github.com/Treon96/ProjectDesign-Studio) (MIT License).
Форк: `https://github.com/fafry/ProjectDesign-Studio`.
