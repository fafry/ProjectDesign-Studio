"""Loopback-only Python AI-worker entrypoint for the hybrid Rust (Tauri 2 + axum) architecture.

Runs the existing FastAPI application (`backend.main:app`) strictly on 127.0.0.1 so that
only the Rust Core Server (`pd-server`) exposes network endpoints to WebView2 and LAN clients.

Security:
  - Always refuses non-loopback hosts.
  - When `PROJECTDESIGN_WORKER_TOKEN` is set, every request (except `/api/health`) must carry
    a matching `X-Worker-Token` header verified in constant time.
  - Exposes `POST /internal/shutdown` (token-protected) for graceful termination from Rust.
"""
from __future__ import annotations

import argparse
import hmac
import logging
import os
import sys
import threading


def _resolve_paths() -> tuple[str, str]:
    app_dir = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    repo_root = os.path.dirname(app_dir)
    return app_dir, repo_root


def _disable_windows_console_quick_edit() -> None:
    if os.name != "nt":
        return
    try:
        import ctypes

        kernel32 = ctypes.windll.kernel32
        STD_INPUT_HANDLE = -10
        ENABLE_QUICK_EDIT_MODE = 0x0040
        ENABLE_EXTENDED_FLAGS = 0x0080
        handle = kernel32.GetStdHandle(STD_INPUT_HANDLE)
        if not handle or handle == -1:
            return
        mode = ctypes.c_uint32(0)
        if kernel32.GetConsoleMode(handle, ctypes.byref(mode)):
            new_mode = (mode.value & ~ENABLE_QUICK_EDIT_MODE) | ENABLE_EXTENDED_FLAGS
            kernel32.SetConsoleMode(handle, new_mode)
    except Exception:
        pass


def _configure_env() -> None:
    _disable_windows_console_quick_edit()
    os.environ.setdefault("TQDM_DISABLE", "1")
    os.environ.setdefault("HF_HUB_DISABLE_PROGRESS_BARS", "1")
    os.environ.setdefault("PYTHONUNBUFFERED", "1")


def _install_worker_controls(app, worker_token: str, trigger_shutdown):
    from fastapi import Request
    from fastapi.responses import JSONResponse

    if worker_token:

        @app.middleware("http")
        async def _require_worker_token(request: Request, call_next):
            # Health check stays open for supervisor polling on loopback.
            if request.url.path == "/api/health":
                return await call_next(request)
            provided = request.headers.get("X-Worker-Token", "")
            if not provided or not hmac.compare_digest(provided, worker_token):
                return JSONResponse(
                    status_code=401,
                    content={"detail": "Invalid or missing X-Worker-Token"},
                )
            return await call_next(request)

    @app.post("/internal/shutdown", include_in_schema=False)
    def _internal_shutdown():
        threading.Timer(0.15, trigger_shutdown).start()
        return {"status": "shutting_down"}

    @app.get("/internal/worker-info", include_in_schema=False)
    def _internal_worker_info():
        return {
            "role": "ai_worker",
            "pid": os.getpid(),
            "auth_enabled": bool(worker_token),
        }


def main(argv: list[str] | None = None) -> int:
    _configure_env()

    app_dir, repo_root = _resolve_paths()
    for p in (app_dir, repo_root):
        if p not in sys.path:
            sys.path.insert(0, p)

    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s [ai-worker] [%(levelname)s] %(message)s",
    )
    logger = logging.getLogger("ProjectDesignAIWorker")

    parser = argparse.ArgumentParser(description="ProjectDesign Studio loopback AI-worker")
    parser.add_argument("--host", default="127.0.0.1", help="Loopback bind host (127.0.0.1 or ::1)")
    parser.add_argument(
        "--port",
        type=int,
        default=int(os.environ.get("PROJECTDESIGN_PORT", "8766")),
        help="Loopback bind port",
    )
    parser.add_argument(
        "--token-env",
        default="PROJECTDESIGN_WORKER_TOKEN",
        help="Environment variable containing the shared X-Worker-Token",
    )
    args = parser.parse_args(argv)

    if args.host not in ("127.0.0.1", "::1", "localhost"):
        logger.error("Refusing to bind AI-worker to non-loopback host: %s", args.host)
        return 2

    worker_token = os.environ.get(args.token_env, "").strip()

    import uvicorn
    from backend.main import app

    config = uvicorn.Config(
        app=app,
        host=args.host,
        port=args.port,
        log_level="warning",
        log_config=None,
    )
    server = uvicorn.Server(config)

    def _trigger_shutdown() -> None:
        logger.info("Graceful shutdown requested via /internal/shutdown")
        server.should_exit = True

    _install_worker_controls(app, worker_token, _trigger_shutdown)

    logger.info("Starting AI-worker on %s:%s (token_auth=%s)", args.host, args.port, bool(worker_token))
    server.run()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
