"""Windows helpers: DPI, dark titlebar, single-instance, sleep guard."""

from __future__ import annotations

import ctypes
from typing import Optional


def ensure_dpi_awareness() -> None:
    """Make Tk crisp on 125/150/200% scaling. Call before creating Tk()."""
    try:
        shcore = ctypes.windll.shcore  # type: ignore[attr-defined]
        # PROCESS_PER_MONITOR_DPI_AWARE = 2, PROCESS_SYSTEM_DPI_AWARE = 1
        try:
            shcore.SetProcessDpiAwareness(2)
        except OSError:
            try:
                shcore.SetProcessDpiAwareness(1)
            except OSError:
                pass
        return
    except (AttributeError, OSError):
        pass
    try:
        ctypes.windll.user32.SetProcessDPIAware()  # type: ignore[attr-defined]
    except (AttributeError, OSError):
        pass


def enable_dark_titlebar(root) -> None:
    """Best-effort dark title bar on Windows 10 20H1+ / 11. Never raises."""
    try:
        hwnd = root.winfo_id()
    except Exception:
        return
    try:
        dwmapi = ctypes.windll.dwmapi  # type: ignore[attr-defined]
        value = ctypes.c_int(1)
        # 20 = DWMWA_USE_IMMERSIVE_DARK_MODE (20H1+), 19 = pre-20H1 build.
        for attr in (20, 19):
            try:
                if dwmapi.DwmSetWindowAttribute(hwnd, attr, ctypes.byref(value), ctypes.sizeof(value)) == 0:
                    return
            except OSError:
                continue
    except (AttributeError, OSError):
        pass


# -- keep-awake guard -------------------------------------------------------

_ES_CONTINUOUS = 0x80000000
_ES_SYSTEM_REQUIRED = 0x00000001


def keep_awake_begin() -> bool:
    """Tell Windows not to auto-sleep while our timer waits.

    Uses ES_SYSTEM_REQUIRED only (screen may still turn off — good for a
    sleep timer). Returns True if the OS accepted it.
    """
    try:
        prev = ctypes.windll.kernel32.SetThreadExecutionState(  # type: ignore[attr-defined]
            _ES_CONTINUOUS | _ES_SYSTEM_REQUIRED
        )
        return bool(prev)
    except (AttributeError, OSError):
        return False


def keep_awake_end() -> None:
    try:
        ctypes.windll.kernel32.SetThreadExecutionState(_ES_CONTINUOUS)  # type: ignore[attr-defined]
    except (AttributeError, OSError):
        pass


class KeepAwake:
    """Idempotent guard: begin on start, end on cancel/fire/quit."""

    def __init__(self) -> None:
        self._held = False
        self.enabled = True

    def acquire(self) -> None:
        if self.enabled and not self._held:
            keep_awake_begin()
            self._held = True

    def release(self) -> None:
        if self._held:
            keep_awake_end()
            self._held = False


# -- single instance ----------------------------------------------------------

class SingleInstance:
    """Local mutex so two copies cannot schedule competing shutdowns."""

    MUTEX_NAME = "Local\\SleepTimer_Mutex_v1"

    def __init__(self) -> None:
        self._handle: Optional[int] = None
        self.is_first = True
        try:
            kernel32 = ctypes.windll.kernel32  # type: ignore[attr-defined]
            CreateMutexW = kernel32.CreateMutexW
            CreateMutexW.argtypes = [ctypes.c_void_p, ctypes.c_bool, ctypes.c_wchar_p]
            CreateMutexW.restype = ctypes.c_void_p
            handle = CreateMutexW(None, False, self.MUTEX_NAME)
            err = kernel32.GetLastError()
            # ERROR_ALREADY_EXISTS = 183
            self._handle = handle
            self.is_first = err != 183
        except (AttributeError, OSError):
            self.is_first = True

    def close(self) -> None:
        if self._handle:
            try:
                ctypes.windll.kernel32.CloseHandle(self._handle)  # type: ignore[attr-defined]
            except (AttributeError, OSError):
                pass
            self._handle = None


def clamp_geometry(root, geometry: str) -> str:
    """Clamp a saved WxH+X+Y to the current screen so restored windows are visible."""
    try:
        import re

        m = re.match(r"(\d+)x(\d+)\+(-?\d+)\+(-?\d+)$", geometry.strip())
        if not m:
            return ""
        w, h, x, y = map(int, m.groups())
        sw = root.winfo_screenwidth()
        sh = root.winfo_screenheight()
        w = max(380, min(w, sw))
        h = max(560, min(h, sh))
        x = max(-w + 80, min(x, sw - 80))
        y = max(0, min(y, sh - 80))
        return f"{w}x{h}+{x}+{y}"
    except Exception:
        return ""
