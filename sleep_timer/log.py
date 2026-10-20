"""File logging for a GUI app with no console (exe has console=False)."""

from __future__ import annotations

import logging
import logging.handlers
import os
from pathlib import Path


def log_path() -> Path:
    base = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA") or str(Path.home())
    folder = Path(base) / "SleepTimer"
    try:
        folder.mkdir(parents=True, exist_ok=True)
    except OSError:
        pass
    return folder / "sleep_timer.log"


def setup_logging() -> logging.Logger:
    logger = logging.getLogger("sleep_timer")
    if logger.handlers:
        return logger
    logger.setLevel(logging.INFO)
    try:
        handler = logging.handlers.RotatingFileHandler(  # type: ignore[attr-defined]
            str(log_path()), maxBytes=256 * 1024, backupCount=2, encoding="utf-8"
        )
    except Exception:
        handler = logging.NullHandler()  # type: ignore[assignment]
    handler.setFormatter(logging.Formatter("%(asctime)s %(levelname)s %(name)s: %(message)s"))
    logger.addHandler(handler)
    return logger
