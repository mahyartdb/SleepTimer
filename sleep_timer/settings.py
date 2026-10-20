"""Persist last-used settings under %APPDATA%\\SleepTimer\\settings.json.

Hardened: per-field coercion (a corrupt value resets that field, not the
whole file), atomic writes (temp + replace), corrupt-file backup.
"""

from __future__ import annotations

import json
import os
from dataclasses import asdict, dataclass, fields
from pathlib import Path

from sleep_timer.actions import ACTIONS


@dataclass
class Settings:
    hours: int = 0
    minutes: int = 30
    seconds: int = 0
    action: str = "shutdown"
    mode: str = "countdown"  # countdown | schedule
    schedule_hour: int = 23
    schedule_minute: int = 30
    always_on_top: bool = False
    start_minimized: bool = False
    close_to_tray: bool = True
    prevent_sleep_while_waiting: bool = True
    force_close_apps: bool = False
    sound_enabled: bool = True
    warn_seconds: int = 60
    geometry: str = ""

    def clamp(self) -> Settings:
        self.hours = _coerce_int(self.hours, 0, 0, 99)
        self.minutes = _coerce_int(self.minutes, 30, 0, 59)
        self.seconds = _coerce_int(self.seconds, 0, 0, 59)
        self.schedule_hour = _coerce_int(self.schedule_hour, 23, 0, 23)
        self.schedule_minute = _coerce_int(self.schedule_minute, 30, 0, 59)
        self.warn_seconds = _coerce_int(self.warn_seconds, 60, 10, 300)
        if self.action not in ACTIONS:
            self.action = "shutdown"
        if self.mode not in ("countdown", "schedule"):
            self.mode = "countdown"
        self.always_on_top = bool(self.always_on_top)
        self.start_minimized = bool(self.start_minimized)
        self.close_to_tray = bool(self.close_to_tray)
        self.prevent_sleep_while_waiting = bool(self.prevent_sleep_while_waiting)
        self.force_close_apps = bool(self.force_close_apps)
        self.sound_enabled = bool(self.sound_enabled)
        if not isinstance(self.geometry, str):
            self.geometry = ""
        return self


def _coerce_int(value: object, default: int, lo: int, hi: int) -> int:
    try:
        if isinstance(value, bool):
            return default
        iv = int(str(value).strip() if isinstance(value, str) else int(value))  # type: ignore[arg-type]
    except (ValueError, TypeError, AttributeError):
        return default
    return max(lo, min(hi, iv))


def settings_path() -> Path:
    base = os.environ.get("APPDATA") or str(Path.home() / "AppData" / "Roaming")
    folder = Path(base) / "SleepTimer"
    try:
        folder.mkdir(parents=True, exist_ok=True)
    except OSError:
        pass
    return folder / "settings.json"


def load() -> Settings:
    path = settings_path()
    if not path.is_file():
        return Settings()
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError, UnicodeDecodeError):
        _backup_corrupt(path)
        return Settings()
    if not isinstance(raw, dict):
        _backup_corrupt(path)
        return Settings()
    known = {f.name for f in fields(Settings)}
    data = {k: v for k, v in raw.items() if k in known}
    try:
        return Settings(**data).clamp()
    except (TypeError, ValueError):
        _backup_corrupt(path)
        return Settings()


def _backup_corrupt(path: Path) -> None:
    try:
        bak = path.with_suffix(".json.bak")
        if path.is_file():
            bak.write_bytes(path.read_bytes())
    except OSError:
        pass


def save(settings: Settings) -> None:
    settings.clamp()
    path = settings_path()
    try:
        tmp = path.with_suffix(".json.tmp")
        tmp.write_text(json.dumps(asdict(settings), indent=2), encoding="utf-8")
        tmp.replace(path)
    except OSError:
        pass
