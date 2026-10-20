"""System tray helper. Optional when pystray/Pillow are missing."""

from __future__ import annotations

import threading
from pathlib import Path
from typing import Callable

_tray_available = False
try:
    import pystray
    from PIL import Image

    _tray_available = True
except ImportError:
    pystray = None  # type: ignore
    Image = None  # type: ignore


def tray_supported() -> bool:
    return _tray_available


class TrayController:
    def __init__(
        self,
        *,
        app_name: str,
        icon_path: Path | None,
        on_show: Callable[[], None],
        on_cancel: Callable[[], None],
        on_quit: Callable[[], None],
    ) -> None:
        self._app_name = app_name
        self._icon_path = icon_path
        self._on_show = on_show
        self._on_cancel = on_cancel
        self._on_quit = on_quit
        self._icon: object | None = None
        self._thread: threading.Thread | None = None
        self._timer_active = False
        self._lock = threading.Lock()

    def start(self) -> bool:
        if not _tray_available:
            return False
        try:
            image = self._load_image()
            menu = pystray.Menu(
                pystray.MenuItem("Show", lambda: self._safe(self._on_show), default=True),
                pystray.MenuItem(
                    "Cancel timer",
                    lambda: self._safe(self._on_cancel),
                    enabled=lambda _item: self._is_active(),
                ),
                pystray.Menu.SEPARATOR,
                pystray.MenuItem("Quit", lambda: self._safe(self._on_quit)),
            )
            self._icon = pystray.Icon("sleep_timer", image, self._app_name, menu)
        except Exception:
            self._icon = None
            return False

        def run() -> None:
            assert self._icon is not None
            try:
                self._icon.run()
            except Exception:
                pass

        self._thread = threading.Thread(target=run, name="tray", daemon=True)
        self._thread.start()
        return True

    def stop(self) -> None:
        if self._icon is not None:
            try:
                self._icon.stop()
            except Exception:
                pass
            self._icon = None

    def set_active(self, active: bool) -> None:
        with self._lock:
            self._timer_active = active
        self._refresh_menu()

    def set_title(self, title: str) -> None:
        if self._icon is not None:
            try:
                self._icon.title = title
            except Exception:
                pass

    def notify(self, title: str, message: str) -> None:
        if self._icon is not None:
            try:
                self._icon.notify(message, title)
            except Exception:
                pass

    # -- internals --------------------------------------------------------

    def _safe(self, fn: Callable[[], None]) -> None:
        try:
            fn()
        except Exception:
            pass

    def _is_active(self) -> bool:
        with self._lock:
            return self._timer_active

    def _refresh_menu(self) -> None:
        try:
            if self._icon is not None and hasattr(self._icon, "update_menu"):
                self._icon.update_menu()
        except Exception:
            pass

    def _load_image(self):
        assert Image is not None
        if self._icon_path and self._icon_path.is_file():
            try:
                img = Image.open(self._icon_path)
                # Tray wants a small bitmap; 64px scales cleanly on 100-200%.
                if max(img.size) > 64:
                    img = img.resize((64, 64), Image.LANCZOS)
                return img.convert("RGBA")
            except Exception:
                pass
        # Fallback soft blue moon disk.
        img = Image.new("RGBA", (64, 64), (0, 0, 0, 0))
        px = img.load()
        cx, cy, r = 32, 32, 26
        for y in range(64):
            for x in range(64):
                if (x - cx) ** 2 + (y - cy) ** 2 <= r * r:
                    px[x, y] = (110, 168, 200, 255)
                if (x - (cx + 10)) ** 2 + (y - (cy - 6)) ** 2 <= (r - 6) ** 2:
                    px[x, y] = (0, 0, 0, 0)
        return img
