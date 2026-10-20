"""Tkinter shell for Sleep Timer — dark, compact, keyboard-friendly."""

from __future__ import annotations

import logging
import sys
import tkinter as tk
import winsound
from datetime import datetime, timedelta
from pathlib import Path
from tkinter import messagebox

from sleep_timer import APP_NAME, __version__
from sleep_timer import actions as power
from sleep_timer import settings as settings_mod
from sleep_timer import theme
from sleep_timer.log import setup_logging
from sleep_timer.timer import (
    TimerEngine,
    TimerState,
    TickInfo,
    format_hms,
    format_hms_compact,
    seconds_until,
)
from sleep_timer.tray import TrayController, tray_supported
from sleep_timer.winutil import (
    SingleInstance,
    clamp_geometry,
    enable_dark_titlebar,
    ensure_dpi_awareness,
    KeepAwake,
)

log = setup_logging()


def resource_path(*parts: str) -> Path:
    """Resolve assets for source runs and PyInstaller frozen builds."""
    if getattr(sys, "frozen", False) and hasattr(sys, "_MEIPASS"):
        base = Path(getattr(sys, "_MEIPASS"))
    else:
        base = Path(__file__).resolve().parent.parent
    return base.joinpath(*parts)


class SleepTimerApp:
    PRESETS = (
        ("15m", 0, 15),
        ("30m", 0, 30),
        ("45m", 0, 45),
        ("1h", 1, 0),
        ("1.5h", 1, 30),
        ("2h", 2, 0),
    )
    SCHEDULE_QUICK = (
        ("+1h", None, None, 60),
        ("+2h", None, None, 120),
        ("23:00", 23, 0, None),
        ("07:00", 7, 0, None),
    )

    def __init__(self, root: tk.Tk) -> None:
        self.root = root
        self.settings = settings_mod.load()
        self.engine = TimerEngine()
        self.engine.set_callbacks(self._on_tick, self._on_fire)
        self.keep_awake = KeepAwake()
        self.keep_awake.enabled = bool(self.settings.prevent_sleep_while_waiting)

        self._tick_job: str | None = None
        self._beeped_for: int | None = None
        self._last_shown_second: int | None = None
        self._tray: TrayController | None = None
        self._quitting = False
        self._os_grace_active = False
        self._action_buttons: dict[str, tk.Button] = {}
        self._mode_buttons: dict[str, tk.Button] = {}

        self.hours_var = tk.StringVar(value=str(self.settings.hours))
        self.mins_var = tk.StringVar(value=str(self.settings.minutes))
        self.secs_var = tk.StringVar(value=str(getattr(self.settings, "seconds", 0)))
        self.action = tk.StringVar(value=self.settings.action)
        self.mode = tk.StringVar(value=self.settings.mode)
        self.sched_hour = tk.StringVar(value=f"{self.settings.schedule_hour:02d}")
        self.sched_min = tk.StringVar(value=f"{self.settings.schedule_minute:02d}")
        self.always_on_top = tk.BooleanVar(value=self.settings.always_on_top)
        self.start_minimized = tk.BooleanVar(value=self.settings.start_minimized)
        self.close_to_tray = tk.BooleanVar(value=self.settings.close_to_tray)
        self.prevent_sleep = tk.BooleanVar(value=getattr(self.settings, "prevent_sleep_while_waiting", True))
        self.force_close = tk.BooleanVar(value=getattr(self.settings, "force_close_apps", False))
        self.sound_on = tk.BooleanVar(value=getattr(self.settings, "sound_enabled", True))

        self._configure_root()
        self._build_ui()
        self._bind_keys()
        self._apply_topmost()
        self._start_tray()
        self._refresh_action_cards()
        self._refresh_mode_buttons()
        self.root.protocol("WM_DELETE_WINDOW", self._on_close)

        if self.settings.start_minimized and tray_supported() and self._tray:
            self.root.after(200, self._hide_to_tray)
        self._refresh_mode_panels()
        self._update_idle_preview()

    # -- window ----------------------------------------------------------

    def _configure_root(self) -> None:
        self.root.title(APP_NAME)
        self.root.minsize(430, 640)
        self.root.configure(bg=theme.BG)
        enable_dark_titlebar(self.root)
        icon = resource_path("assets", "icon.ico")
        if icon.is_file():
            try:
                self.root.iconbitmap(default=str(icon))
            except tk.TclError:
                pass
        geo = clamp_geometry(self.root, self.settings.geometry) if self.settings.geometry else ""
        if geo:
            try:
                self.root.geometry(geo)
            except tk.TclError:
                self._center(460, 780)
        else:
            self._center(460, 780)

    def _center(self, w: int, h: int) -> None:
        self.root.update_idletasks()
        sw = self.root.winfo_screenwidth()
        sh = self.root.winfo_screenheight()
        w = min(w, sw)
        h = min(h, sh)
        x = (sw - w) // 2
        y = max(0, (sh - h) // 2)
        self.root.geometry(f"{w}x{h}+{x}+{y}")

    # -- ui ---------------------------------------------------------------

    def _build_ui(self) -> None:
        outer = tk.Canvas(self.root, bg=theme.BG, highlightthickness=0)
        scrollbar = tk.Scrollbar(self.root, orient="vertical", command=outer.yview)
        outer.configure(yscrollcommand=scrollbar.set)
        outer.pack(side="left", fill="both", expand=True)
        # Only show the scrollbar when content overflows.
        self._scrollbar = scrollbar
        self._outer = outer

        body = tk.Frame(outer, bg=theme.BG)
        self._body_window = outer.create_window((0, 0), window=body, anchor="nw")

        def _sync_scroll(_e=None) -> None:
            outer.configure(scrollregion=outer.bbox("all"))
            try:
                needs = body.winfo_reqheight() > outer.winfo_height()
            except tk.TclError:
                needs = False
            if needs:
                scrollbar.pack(side="right", fill="y")
            else:
                scrollbar.pack_forget()
            outer.itemconfig(self._body_window, width=outer.winfo_width())

        body.bind("<Configure>", _sync_scroll)
        outer.bind("<Configure>", _sync_scroll)
        outer.bind_all("<MouseWheel>", self._on_mousewheel, add="+")

        self._header(body)
        self._timer_card(body)
        self._mode_section(body)
        self._duration_section(body)
        self._action_section(body)
        self._prefs_section(body)
        self._controls_section(body)
        self._footer(body)
        self._sync_scroll = _sync_scroll

    def _on_mousewheel(self, event) -> None:
        try:
            if self._body_window is None:
                return
            # Only scroll when content overflows.
            if self._scrollbar.winfo_ismapped():
                self._outer.yview_scroll(int(-event.delta / 120), "units")
        except (tk.TclError, AttributeError):
            pass

    def _section_label(self, parent, text: str) -> None:
        tk.Label(
            parent, text=text.upper(), font=(theme.FONT_UI, 8, "bold"),
            fg=theme.FG_DIM, bg=theme.BG,
        ).pack(anchor="w", padx=24, pady=(14, 4))

    def _header(self, parent) -> None:
        header = tk.Frame(parent, bg=theme.BG)
        header.pack(fill="x", padx=24, pady=(18, 0))
        left = tk.Frame(header, bg=theme.BG)
        left.pack(side="left")
        tk.Label(left, text="\u263e  " + APP_NAME, font=(theme.FONT_UI_SEMIBOLD, 20),
                 fg=theme.FG, bg=theme.BG).pack(anchor="w")
        tk.Label(left, text="Set a timer, then go to sleep. Your PC powers down for you.",
                 font=(theme.FONT_UI, 10), fg=theme.FG_MUTED, bg=theme.BG,
                 wraplength=340, justify="left").pack(anchor="w", pady=(2, 0))
        pill = tk.Label(header, text=f"v{__version__}", font=(theme.FONT_UI, 8, "bold"),
                        fg=theme.ACCENT_SOFT, bg=theme.BG_RAISED, padx=8, pady=3)
        pill.pack(side="right", anchor="n")

    def _timer_card(self, parent) -> None:
        card = tk.Frame(parent, bg=theme.BG_CARD, padx=20, pady=16)
        card.pack(fill="x", padx=24, pady=(14, 0))
        self.countdown = tk.Label(card, text="00:00:00", font=(theme.FONT_MONO, 44, "bold"),
                                  fg=theme.ACCENT_SOFT, bg=theme.BG_CARD)
        self.countdown.pack()
        self.ends_at_label = tk.Label(card, text="", font=(theme.FONT_UI, 10),
                                      fg=theme.FG_MUTED, bg=theme.BG_CARD)
        self.ends_at_label.pack(pady=(0, 8))
        self.progress = tk.Canvas(card, height=8, bg=theme.BG_RAISED, highlightthickness=0)
        self.progress.pack(fill="x", pady=(0, 10))
        self.progress.bind("<Configure>", lambda _e: self._draw_progress())
        self._progress_frac = 0.0
        pill_row = tk.Frame(card, bg=theme.BG_CARD)
        pill_row.pack()
        self.status_pill = tk.Label(pill_row, text="Ready", font=(theme.FONT_UI, 9, "bold"),
                                    fg=theme.FG_MUTED, bg=theme.BG_RAISED, padx=12, pady=4)
        self.status_pill.pack()
        self.status_detail = tk.Label(card, text="", font=(theme.FONT_UI, 9),
                                      fg=theme.FG_DIM, bg=theme.BG_CARD)
        self.status_detail.pack(pady=(6, 0))

    def _mode_section(self, parent) -> None:
        self._section_label(parent, "Mode")
        row = tk.Frame(parent, bg=theme.BG)
        row.pack(fill="x", padx=24)
        for value, text in (("countdown", "\u23f3  Countdown"), ("schedule", "\U0001f557  At clock time")):
            btn = tk.Button(row, text=text, font=(theme.FONT_UI_SEMIBOLD, 10),
                            fg=theme.FG_MUTED, bg=theme.BG_RAISED,
                            activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                            relief="flat", cursor="hand2",
                            command=lambda v=value: self._set_mode(v))
            btn.pack(side="left", fill="x", expand=True, padx=(0, 6) if value == "countdown" else (6, 0),
                     ipady=8)
            self._mode_buttons[value] = btn
        self.mode_body = tk.Frame(parent, bg=theme.BG)
        self.mode_body.pack(fill="x")
        self.countdown_panel = tk.Frame(self.mode_body, bg=theme.BG)
        self.schedule_panel = tk.Frame(self.mode_body, bg=theme.BG)

    def _duration_section(self, parent) -> None:
        # Countdown inputs H : M : S
        box = tk.Frame(self.countdown_panel, bg=theme.BG)
        box.pack(fill="x", padx=24, pady=(10, 0))
        vcmd = self.root.register(self._validate_digits)
        self._time_entries: list[tk.Entry] = []
        for label, var, maxlen in (("Hours", self.hours_var, 2), ("Minutes", self.mins_var, 2), ("Seconds", self.secs_var, 2)):
            col = tk.Frame(box, bg=theme.BG)
            col.pack(side="left", expand=True, fill="x", padx=(0, 8))
            tk.Label(col, text=label, font=(theme.FONT_UI, 9),
                     fg=theme.FG_MUTED, bg=theme.BG).pack(anchor="w")
            entry = tk.Entry(col, textvariable=var, width=5, font=(theme.FONT_UI, 16),
                             bg=theme.BG_INPUT, fg=theme.FG, insertbackground=theme.FG,
                             relief="flat", justify="center",
                             validate="key", validatecommand=(vcmd, "%P", maxlen))
            entry.pack(fill="x", ipady=8, pady=(4, 0))
            entry.bind("<KeyRelease>", lambda _e: self._update_idle_preview())
            entry.bind("<FocusOut>", lambda _e: self._clamp_time_entries())
            entry.bind("<FocusIn>", lambda e: e.widget.select_range(0, "end"))
            self._time_entries.append(entry)

        tk.Label(self.countdown_panel, text="Quick presets", font=(theme.FONT_UI, 9),
                 fg=theme.FG_MUTED, bg=theme.BG).pack(anchor="w", padx=24, pady=(12, 6))
        grid = tk.Frame(self.countdown_panel, bg=theme.BG)
        grid.pack(fill="x", padx=21)
        for i, (label, h, m) in enumerate(self.PRESETS):
            btn = tk.Button(grid, text=label, font=(theme.FONT_UI, 10),
                            fg="#c5d4e0", bg=theme.BG_BUTTON,
                            activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                            relief="flat", cursor="hand2",
                            command=lambda hh=h, mm=m: self._apply_preset(hh, mm))
            btn.grid(row=i // 3, column=i % 3, sticky="ew", padx=3, pady=3, ipady=7)
        for c in range(3):
            grid.columnconfigure(c, weight=1)

        # Schedule inputs
        sbox = tk.Frame(self.schedule_panel, bg=theme.BG)
        sbox.pack(fill="x", padx=24, pady=(10, 0))
        tk.Label(sbox, text="Target time (24-hour)", font=(theme.FONT_UI, 9),
                 fg=theme.FG_MUTED, bg=theme.BG).pack(anchor="w")
        row = tk.Frame(sbox, bg=theme.BG)
        row.pack(anchor="w", pady=(6, 0))
        for var, maxlen in ((self.sched_hour, 2), (self.sched_min, 2)):
            entry = tk.Entry(row, textvariable=var, width=4, font=(theme.FONT_UI, 18),
                             bg=theme.BG_INPUT, fg=theme.FG, insertbackground=theme.FG,
                             relief="flat", justify="center",
                             validate="key", validatecommand=(vcmd, "%P", maxlen))
            entry.pack(side="left", ipady=8, padx=(0, 4))
            entry.bind("<KeyRelease>", lambda _e: self._update_idle_preview())
            entry.bind("<FocusOut>", lambda _e: self._clamp_schedule_entries())
            entry.bind("<FocusIn>", lambda e: e.widget.select_range(0, "end"))
            if var is self.sched_hour:
                tk.Label(row, text=":", font=(theme.FONT_MONO, 18),
                         fg=theme.FG, bg=theme.BG).pack(side="left", padx=4)
        tk.Label(self.schedule_panel,
                 text="If the time already passed today, the timer uses tomorrow.",
                 font=(theme.FONT_UI, 9), fg=theme.FG_DIM, bg=theme.BG,
                 wraplength=380, justify="left").pack(anchor="w", padx=24, pady=(8, 0))
        qrow = tk.Frame(self.schedule_panel, bg=theme.BG)
        qrow.pack(fill="x", padx=21, pady=(8, 0))
        for label, hh, mm, rel in self.SCHEDULE_QUICK:
            btn = tk.Button(qrow, text=label, font=(theme.FONT_UI, 10),
                            fg="#c5d4e0", bg=theme.BG_BUTTON,
                            activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                            relief="flat", cursor="hand2",
                            command=lambda h=hh, m=mm, r=rel: self._apply_schedule_quick(h, m, r))
            btn.pack(side="left", fill="x", expand=True, padx=3, ipady=6)

    def _action_section(self, parent) -> None:
        self._section_label(parent, "When the timer ends")
        grid = tk.Frame(parent, bg=theme.BG)
        grid.pack(fill="x", padx=21)
        hibernate_ok = power.is_hibernate_available()
        for i, key in enumerate(power.ACTION_ORDER):
            spec = power.ACTIONS[key]
            icon = power.ACTION_ICONS.get(key, "")
            text = f"{icon}  {spec.label}\n{spec.hint}"
            state = "normal"
            if key == "hibernate" and not hibernate_ok:
                text = f"{icon}  Hibernate — unavailable\nEnable via powercfg /hibernate on"
                state = "disabled"
            btn = tk.Button(grid, text=text, font=(theme.FONT_UI, 10),
                            fg=theme.FG if state == "normal" else theme.FG_DIM,
                            bg=theme.BG_BUTTON, justify="left", anchor="w",
                            activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                            relief="flat", cursor="hand2", state=state, padx=12, pady=8,
                            command=lambda k=key: self._select_action(k))
            btn.grid(row=i // 2, column=i % 2, sticky="ew", padx=3, pady=3)
            self._action_buttons[key] = btn
        for c in range(2):
            grid.columnconfigure(c, weight=1)

    def _prefs_section(self, parent) -> None:
        self._section_label(parent, "Preferences")
        grid = tk.Frame(parent, bg=theme.BG)
        grid.pack(fill="x", padx=24)
        items = (
            ("Always on top", self.always_on_top, self._toggle_topmost),
            ("Close to tray", self.close_to_tray, self._persist_prefs),
            ("Start minimized", self.start_minimized, self._persist_prefs),
            ("Keep PC awake while waiting", self.prevent_sleep, self._toggle_keep_awake),
            ("Force close apps", self.force_close, self._persist_prefs),
            ("Warning sounds", self.sound_on, self._persist_prefs),
        )
        for i, (text, var, cmd) in enumerate(items):
            cb = tk.Checkbutton(grid, text=text, variable=var, command=cmd,
                                font=(theme.FONT_UI, 10), fg="#c5d4e0", bg=theme.BG,
                                activebackground=theme.BG, activeforeground=theme.FG,
                                selectcolor=theme.BG_RAISED, cursor="hand2", anchor="w")
            cb.grid(row=i // 2, column=i % 2, sticky="ew", pady=2)
        for c in range(2):
            grid.columnconfigure(c, weight=1)
        tk.Label(parent, text="Force close: shutdown/restart won't wait for unsaved work. Off = safer.",
                 font=(theme.FONT_UI, 8), fg=theme.FG_DIM, bg=theme.BG,
                 wraplength=400, justify="left").pack(anchor="w", padx=24, pady=(6, 0))

    def _controls_section(self, parent) -> None:
        controls = tk.Frame(parent, bg=theme.BG)
        controls.pack(fill="x", padx=24, pady=(16, 4))
        self.start_btn = tk.Button(controls, text="\u25b6  Start timer   (Enter)",
                                   font=(theme.FONT_UI_SEMIBOLD, 12),
                                   fg="#0b1220", bg=theme.ACCENT,
                                   activebackground=theme.ACCENT_SOFT, activeforeground="#0b1220",
                                   relief="flat", cursor="hand2", command=self.start_timer)
        self.start_btn.pack(fill="x", ipady=11)

        self.running_row = tk.Frame(controls, bg=theme.BG)
        self.pause_btn = tk.Button(self.running_row, text="\u23f8  Pause",
                                   font=(theme.FONT_UI_SEMIBOLD, 11), fg=theme.FG, bg=theme.BG_BUTTON,
                                   activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                                   relief="flat", cursor="hand2", command=self.toggle_pause)
        self.pause_btn.pack(side="left", fill="x", expand=True, ipady=10, padx=(0, 4))
        self.extend_btn = tk.Button(self.running_row, text="+5 min",
                                    font=(theme.FONT_UI_SEMIBOLD, 11), fg=theme.FG, bg=theme.BG_BUTTON,
                                    activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                                    relief="flat", cursor="hand2", command=self.extend_five)
        self.extend_btn.pack(side="left", fill="x", expand=True, ipady=10, padx=(4, 4))
        self.cancel_btn = tk.Button(self.running_row, text="Cancel  (Esc)",
                                    font=(theme.FONT_UI_SEMIBOLD, 11), fg="#fff", bg="#4a2c2c",
                                    activebackground="#633c3c", activeforeground="#fff",
                                    relief="flat", cursor="hand2", command=self.cancel_timer)
        self.cancel_btn.pack(side="left", fill="x", expand=True, ipady=10, padx=(4, 0))

    def _footer(self, parent) -> None:
        footer = tk.Frame(parent, bg=theme.BG)
        footer.pack(fill="x", padx=24, pady=(10, 20))
        tk.Button(footer, text="About", font=(theme.FONT_UI, 9), fg=theme.FG_MUTED, bg=theme.BG,
                  activebackground=theme.BG, activeforeground=theme.FG,
                  relief="flat", cursor="hand2", command=self._show_about).pack(side="left")
        tk.Label(footer, text="Minimize keeps the timer running",
                 font=(theme.FONT_UI, 8), fg=theme.FG_DIM, bg=theme.BG).pack(side="right")

    # -- input helpers --------------------------------------------------------

    def _validate_digits(self, proposed: str, maxlen: str) -> bool:
        if proposed == "":
            return True
        try:
            n = int(maxlen)
        except ValueError:
            n = 3
        return proposed.isdigit() and len(proposed) <= n

    def _clamp_time_entries(self) -> None:
        self.hours_var.set(self._clamp_num(self.hours_var.get(), 0, 99, 0))
        self.mins_var.set(self._clamp_num(self.mins_var.get(), 0, 59, 30 if self.mins_var.get().strip() == "" else 0))
        self.secs_var.set(self._clamp_num(self.secs_var.get(), 0, 59, 0))
        self._update_idle_preview()

    def _clamp_schedule_entries(self) -> None:
        try:
            h = int(self.sched_hour.get().strip() or "0")
        except ValueError:
            h = 23
        try:
            m = int(self.sched_min.get().strip() or "0")
        except ValueError:
            m = 30
        self.sched_hour.set(f"{max(0, min(23, h)):02d}")
        self.sched_min.set(f"{max(0, min(59, m)):02d}")
        self._update_idle_preview()

    @staticmethod
    def _clamp_num(raw: str, lo: int, hi: int, default: int) -> str:
        try:
            v = int(raw.strip() or str(default))
        except ValueError:
            v = default
        return str(max(lo, min(hi, v)))

    def _bind_keys(self) -> None:
        self.root.bind("<Return>", lambda _e: self.start_timer())
        self.root.bind("<Escape>", lambda _e: self.cancel_timer())
        self.root.bind("<Control-s>", lambda _e: self.start_timer())
        self.root.bind("<Control-q>", lambda _e: self._quit_app())

    def _start_tray(self) -> None:
        if not tray_supported():
            return
        self._tray = TrayController(
            app_name=APP_NAME,
            icon_path=resource_path("assets", "icon.ico"),
            on_show=self._show_from_tray,
            on_cancel=lambda: self.root.after(0, self.cancel_timer),
            on_quit=lambda: self.root.after(0, self._quit_app),
        )
        if not self._tray.start():
            self._tray = None

    # -- mode / presets / actions --------------------------------------------

    def _set_mode(self, value: str) -> None:
        if self.engine.is_active:
            return
        self.mode.set(value)
        self._refresh_mode_panels()
        self._refresh_mode_buttons()
        self._update_idle_preview()

    def _on_mode_change(self) -> None:
        self._refresh_mode_panels()
        self._refresh_mode_buttons()
        self._update_idle_preview()

    def _refresh_mode_buttons(self) -> None:
        current = self.mode.get()
        for value, btn in self._mode_buttons.items():
            active = value == current
            btn.config(bg=theme.ACCENT_DEEP if active else theme.BG_RAISED,
                       fg=theme.FG if active else theme.FG_MUTED)

    def _refresh_action_cards(self) -> None:
        current = self.action.get()
        for key, btn in self._action_buttons.items():
            if str(btn.cget("state")) == "disabled":
                continue
            active = key == current
            btn.config(bg=theme.ACCENT_DEEP if active else theme.BG_BUTTON,
                       fg=theme.FG if active else "#c5d4e0")

    def _select_action(self, key: str) -> None:
        if self.engine.is_active:
            return
        self.action.set(key)
        self._refresh_action_cards()
        self._update_idle_preview()

    def _refresh_mode_panels(self) -> None:
        self.countdown_panel.pack_forget()
        self.schedule_panel.pack_forget()
        if self.mode.get() == "schedule":
            self.schedule_panel.pack(fill="x")
        else:
            self.countdown_panel.pack(fill="x")
        try:
            self._sync_scroll()
        except (AttributeError, tk.TclError):
            pass

    def _apply_preset(self, hours: int, minutes: int) -> None:
        if self.engine.is_active:
            return
        self.hours_var.set(str(hours))
        self.mins_var.set(str(minutes))
        self.secs_var.set("0")
        self.mode.set("countdown")
        self._refresh_mode_panels()
        self._refresh_mode_buttons()
        self._update_idle_preview()
        total = hours * 3600 + minutes * 60
        self._set_status("idle", "Ready", f"Preset: {format_hms_compact(total)}")

    def _apply_schedule_quick(self, hh: int | None, mm: int | None, rel_minutes: int | None) -> None:
        if self.engine.is_active:
            return
        if rel_minutes is not None:
            target = datetime.now() + timedelta(minutes=rel_minutes)
            hh, mm = target.hour, target.minute
        assert hh is not None and mm is not None
        self.sched_hour.set(f"{hh:02d}")
        self.sched_min.set(f"{mm:02d}")
        self.mode.set("schedule")
        self._refresh_mode_panels()
        self._refresh_mode_buttons()
        self._update_idle_preview()

    # -- idle preview ----------------------------------------------------------

    def _update_idle_preview(self) -> None:
        if self.engine.is_active:
            return
        self._progress_frac = 0.0
        self._draw_progress()
        if self.mode.get() == "schedule":
            parsed = self._parse_schedule()
            if parsed is None:
                self.countdown.config(text="--:--:--", fg=theme.ACCENT_SOFT)
                self.ends_at_label.config(text="Enter hour 0–23 and minute 0–59")
                return
            hour, minute = parsed
            try:
                secs = seconds_until(hour, minute)
            except ValueError:
                self.countdown.config(text="--:--:--", fg=theme.ACCENT_SOFT)
                return
            self.countdown.config(text=format_hms(secs), fg=theme.ACCENT_SOFT)
            ends = self._schedule_target(hour, minute)
            self.ends_at_label.config(text=f"Ends at {ends.strftime('%H:%M')}  ·  in {format_hms_compact(secs)}")
            self._set_status("idle", "Ready", f"At {hour:02d}:{minute:02d} — {power.action_label(self.action.get())}")
            return
        total = self._parse_duration(show_errors=False)
        if total is None:
            self.countdown.config(text="00:00:00", fg=theme.ACCENT_SOFT)
            self.ends_at_label.config(text="")
            return
        self.countdown.config(text=format_hms(total), fg=theme.ACCENT_SOFT)
        ends = datetime.now() + timedelta(seconds=total)
        self.ends_at_label.config(text=f"Ends at {ends.strftime('%H:%M:%S')}  ·  in {format_hms_compact(total)}")
        self._set_status("idle", "Ready", f"Will {power.action_label(self.action.get()).lower()}")

    @staticmethod
    def _schedule_target(hour: int, minute: int) -> datetime:
        now = datetime.now()
        target = now.replace(hour=hour, minute=minute, second=0, microsecond=0)
        if target <= now:
            target += timedelta(days=1)
        return target

    # -- parse -----------------------------------------------------------------

    def _parse_duration(self, *, show_errors: bool = True) -> int | None:
        try:
            hours = int(self.hours_var.get().strip() or "0")
            mins = int(self.mins_var.get().strip() or "0")
            secs = int(self.secs_var.get().strip() or "0")
        except ValueError:
            if show_errors:
                messagebox.showerror("Invalid time", "Hours, minutes and seconds must be whole numbers.")
            return None
        if hours < 0 or mins < 0 or secs < 0:
            if show_errors:
                messagebox.showerror("Invalid time", "Time cannot be negative.")
            return None
        if mins > 59 or secs > 59:
            if show_errors:
                messagebox.showerror("Invalid time", "Minutes and seconds must be 0–59.")
            return None
        if hours > 99:
            if show_errors:
                messagebox.showerror("Invalid time", "Hours must be 99 or less.")
            return None
        total = hours * 3600 + mins * 60 + secs
        if total <= 0:
            if show_errors:
                messagebox.showerror("Invalid time", "Set a time greater than zero.")
            return None
        if total > 99 * 3600 + 59 * 60 + 59:
            if show_errors:
                messagebox.showerror("Invalid time", "Maximum duration is 99:59:59.")
            return None
        return total

    def _parse_schedule(self, *, show_errors: bool = False) -> tuple[int, int] | None:
        try:
            hour = int(self.sched_hour.get().strip())
            minute = int(self.sched_min.get().strip())
        except ValueError:
            if show_errors:
                messagebox.showerror("Invalid time", "Hour and minute must be whole numbers.")
            return None
        if not (0 <= hour <= 23 and 0 <= minute <= 59):
            if show_errors:
                messagebox.showerror("Invalid time", "Use hour 0–23 and minute 0–59.")
            return None
        return hour, minute

    # -- start / pause / extend / cancel -----------------------------------------

    def start_timer(self) -> None:
        if self.engine.is_active or self._os_grace_active:
            return

        action_key = self.action.get()
        spec = power.ACTIONS.get(action_key)
        if spec is None:
            messagebox.showerror("Unknown action", "Pick a valid power action.")
            return
        ok, warn = power.preflight_check(action_key)
        if not ok:
            messagebox.showerror(f"{spec.label} unavailable", warn)
            return

        mode = self.mode.get()
        if mode == "schedule":
            parsed = self._parse_schedule(show_errors=True)
            if parsed is None:
                return
            hour, minute = parsed
            try:
                total = seconds_until(hour, minute)
            except ValueError as exc:
                messagebox.showerror("Invalid time", str(exc))
                return
            # seconds_until rounds the target :00 down to whole minutes; if the
            # user picked the current minute the result can be a few seconds.
            if total < 5:
                if not messagebox.askyesno(
                    "Very soon",
                    f"That time is only {total}s away.\n\nStart anyway?",
                ):
                    return
                total = max(1, total)
            summary = f"Your PC will {spec.label.lower()} at {hour:02d}:{minute:02d}\n(in {format_hms(total)})."
        else:
            total = self._parse_duration(show_errors=True)
            if total is None:
                return
            hour = minute = 0
            if total < 5:
                if not messagebox.askyesno(
                    "Very short timer",
                    f"Only {total}s — start anyway?",
                ):
                    return
            summary = f"Your PC will {spec.label.lower()} in {format_hms(total)}."
        if warn:
            summary += f"\n\nNote: {warn}"
        if spec.irreversible:
            summary += "\n\nUnsaved work will be lost!" if not self.force_close.get() else \
                "\n\nForce-close is ON: unsaved work will be lost!"
        if self.force_close.get() and action_key in ("shutdown", "restart"):
            summary += "\n(Force close apps: /f)"

        if not messagebox.askyesno("Confirm timer", f"{summary}\n\nStart the timer?"):
            return

        self._persist_from_ui()
        self._beeped_for = None
        self._last_shown_second = None

        try:
            if mode == "schedule":
                self.engine.start_schedule(
                    hour, minute, action_key,
                    warn_seconds=self.settings.warn_seconds,
                    local_grace_seconds=spec.local_grace_seconds,
                )
            else:
                self.engine.start_countdown(
                    total, action_key,
                    warn_seconds=self.settings.warn_seconds,
                    local_grace_seconds=spec.local_grace_seconds,
                )
        except ValueError as exc:
            messagebox.showerror("Could not start", str(exc))
            return

        log.info("timer started mode=%s action=%s total=%s", mode, action_key, format_hms(self.engine.total_seconds))
        if self.keep_awake.enabled:
            self.keep_awake.acquire()
        self._set_running_ui(True)
        self._set_status("run", "Running", f"Will {spec.label.lower()}")
        if self._tray:
            self._tray.set_active(True)
            self._tray.set_title(f"{APP_NAME} — {format_hms(self.engine.remaining_seconds)}")
            self._tray.notify(APP_NAME, f"Timer started. Will {spec.label.lower()}.")
        self._schedule_tick()

    def toggle_pause(self) -> None:
        if not self.engine.is_active or self._os_grace_active:
            return
        if self.engine.is_paused:
            self.engine.resume()
            self.pause_btn.config(text="\u23f8  Pause")
            log.info("timer resumed")
        else:
            if self.engine.state is not TimerState.RUNNING:
                return  # don't pause during final local grace
            self.engine.pause()
            self.pause_btn.config(text="\u25b6  Resume")
            log.info("timer paused")

    def extend_five(self) -> None:
        if not self.engine.is_active or self._os_grace_active:
            return
        if self.engine.state is TimerState.LOCAL_GRACE:
            return
        try:
            if self.engine.extend(300):
                ends = self.engine.ends_at.strftime("%H:%M:%S") if self.engine.ends_at else ""
                self._set_status("run", "Running", f"Extended +5 min · ends {ends}")
                log.info("timer extended +5min")
        except ValueError as exc:
            messagebox.showerror("Could not extend", str(exc))

    def cancel_timer(self) -> None:
        was_active = self.engine.is_active or self._os_grace_active
        self._os_grace_active = False
        self._stop_tick_loop()
        self.engine.cancel()
        self.keep_awake.release()
        power.abort_pending_shutdown()
        self._set_running_ui(False)
        self.countdown.config(fg=theme.ACCENT_SOFT)
        if was_active:
            self._set_status("idle", "Cancelled", "PC will stay on")
            if self._tray:
                self._tray.set_active(False)
                self._tray.set_title(APP_NAME)
                self._tray.notify(APP_NAME, "Timer cancelled.")
            log.info("timer cancelled")
        self._update_idle_preview()

    def _set_running_ui(self, running: bool) -> None:
        if running:
            self.start_btn.pack_forget()
            self.running_row.pack(fill="x")
            self.pause_btn.config(text="\u23f8  Pause")
        else:
            self.running_row.pack_forget()
            self.start_btn.pack(fill="x", ipady=11)
        try:
            self.pause_btn.config(state="normal")
            self.extend_btn.config(state="normal")
        except tk.TclError:
            pass
        state = "disabled" if running else "normal"
        for entry in getattr(self, "_time_entries", []):
            try:
                entry.config(state=state)
            except tk.TclError:
                pass
        for btn in self._action_buttons.values():
            try:
                if str(btn.cget("state")) != "disabled" or not running:
                    # Keep hibernate-unavailable disabled forever.
                    if "unavailable" in str(btn.cget("text")).lower():
                        continue
                    btn.config(state=state)
            except tk.TclError:
                pass
        for btn in self._mode_buttons.values():
            try:
                btn.config(state=state)
            except tk.TclError:
                pass

    # -- tick loop ---------------------------------------------------------------

    def _schedule_tick(self) -> None:
        self._stop_tick_loop()
        self._tick_job = self.root.after(250, self._ui_tick)

    def _stop_tick_loop(self) -> None:
        if self._tick_job is not None:
            try:
                self.root.after_cancel(self._tick_job)
            except Exception:
                pass
            self._tick_job = None

    def _ui_tick(self) -> None:
        self._tick_job = None
        if not self.engine.is_active:
            return
        try:
            self.engine.tick()
        except Exception:
            log.exception("engine tick failed")
            return
        if self.engine.is_active:
            self._tick_job = self.root.after(250, self._ui_tick)

    def _on_tick(self, info: TickInfo) -> None:
        self.countdown.config(text=format_hms(info.remaining_seconds))
        self._progress_frac = info.progress
        self._draw_progress()
        if info.paused:
            self.countdown.config(fg=theme.FG_MUTED)
            self._set_status("pause", "Paused", "Resume or Cancel")
        elif info.state is TimerState.LOCAL_GRACE:
            self.countdown.config(fg=theme.DANGER)
            self._set_status("grace", "Final warning",
                             f"{power.action_label(info.action_key).lower()} very soon — Cancel still works")
            self._maybe_beep(info.remaining_seconds)
            try:
                self.pause_btn.config(state="disabled")
                self.extend_btn.config(state="disabled")
            except tk.TclError:
                pass
        elif info.in_warn_window:
            self.countdown.config(fg=theme.WARN)
            self._set_status("warn", "Running",
                             f"Will {power.action_label(info.action_key).lower()} — {format_hms_compact(info.remaining_seconds)} left")
            self._maybe_beep(info.remaining_seconds)
        else:
            self.countdown.config(fg=theme.ACCENT_SOFT)
            self._set_status("run", "Running",
                             f"Will {power.action_label(info.action_key).lower()}")
        if self.engine.ends_at is not None:
            try:
                self.ends_at_label.config(
                    text=f"Ends at {self.engine.ends_at.strftime('%H:%M:%S')}  ·  in {format_hms_compact(info.remaining_seconds)}")
            except (tk.TclError, AttributeError, ValueError):
                pass
        if self._tray and self._last_shown_second != info.remaining_seconds:
            self._last_shown_second = info.remaining_seconds
            try:
                self._tray.set_title(f"{APP_NAME} — {format_hms(info.remaining_seconds)}")
            except Exception:
                pass

    def _draw_progress(self) -> None:
        try:
            w = self.progress.winfo_width()
            h = self.progress.winfo_height()
            if w <= 1 or h <= 1:
                return
            self.progress.delete("all")
            frac = max(0.0, min(1.0, self._progress_frac))
            fill = int(w * frac)
            color = theme.ACCENT
            if self.engine.is_active and self.engine.remaining_seconds <= self.settings.warn_seconds:
                color = theme.WARN
            if self.engine.state is TimerState.LOCAL_GRACE:
                color = theme.DANGER
            if fill > 0:
                self.progress.create_rectangle(0, 0, fill, h, fill=color, outline="")
        except tk.TclError:
            pass

    def _set_status(self, kind: str, title: str, detail: str = "") -> None:
        styles = {
            "idle": (theme.FG_MUTED, theme.BG_RAISED),
            "run": (theme.ACCENT_SOFT, theme.ACCENT_DEEP),
            "warn": ("#f0c090", theme.WARN_BG),
            "grace": ("#f0a0a0", theme.DANGER_BG),
            "pause": (theme.FG_MUTED, theme.BG_RAISED),
        }
        fg, bg = styles.get(kind, styles["idle"])
        try:
            self.status_pill.config(text=title, fg=fg, bg=bg)
            self.status_detail.config(text=detail)
        except tk.TclError:
            pass

    def _maybe_beep(self, remaining: int) -> None:
        if not self.sound_on.get():
            return
        marks = {60, 30, 10, 5, 4, 3, 2, 1}
        if remaining in marks and self._beeped_for != remaining:
            self._beeped_for = remaining
            try:
                winsound.MessageBeep(winsound.MB_ICONEXCLAMATION)
            except RuntimeError:
                pass
            # Visual flash so a muted PC still warns.
            try:
                self.root.bell()
            except tk.TclError:
                pass

    # -- fire ---------------------------------------------------------------------

    def _on_fire(self, action_key: str) -> None:
        self._stop_tick_loop()
        self.keep_awake.release()
        self._set_running_ui(False)
        if self._tray:
            self._tray.set_active(False)
            self._tray.set_title(APP_NAME)
        force = bool(self.force_close.get())
        log.info("timer fired action=%s force=%s", action_key, force)
        try:
            ok, message = power.execute(action_key, force=force)
        except Exception as exc:  # never let the OS boundary crash the UI
            log.exception("power action crashed")
            ok, message = False, str(exc)
        if not ok:
            self._show_from_tray()  # failure dialog must be visible
            self._set_status("idle", "Action failed", "")
            messagebox.showerror("Action failed", message)
            self._update_idle_preview()
            return
        label = power.action_label(action_key)
        if action_key in ("shutdown", "restart"):
            self._show_from_tray()  # grace countdown must be visible for Cancel
            grace = power.ACTIONS[action_key].os_grace_seconds
            self._watch_os_grace(grace, label)
            if self._tray:
                self._tray.notify(APP_NAME, f"{label} in {grace}s. Cancel to abort.")
        else:
            self._set_status("idle", f"{label} sent", "")
            if self._tray:
                self._tray.notify(APP_NAME, f"{label} triggered.")
            self._update_idle_preview()

    def _watch_os_grace(self, seconds: int, label: str) -> None:
        """Keep Cancel armed for the OS abort window after shutdown/restart."""
        self._os_grace_active = True
        self._set_running_ui(True)
        # During OS grace only Cancel is meaningful.
        try:
            self.pause_btn.config(state="disabled")
            self.extend_btn.config(state="disabled")
        except tk.TclError:
            pass

        def step(left: int) -> None:
            if self._quitting or not getattr(self, "_os_grace_active", False):
                return
            self._set_status("grace", f"{label} queued", f"Cancel aborts ({left}s)")
            self.countdown.config(text=format_hms(left), fg=theme.DANGER)
            self._progress_frac = 1.0
            self._draw_progress()
            if left <= 0:
                self._os_grace_active = False
                try:
                    self.pause_btn.config(state="normal")
                    self.extend_btn.config(state="normal")
                except tk.TclError:
                    pass
                self._set_running_ui(False)
                self._update_idle_preview()
                return
            self.root.after(1000, lambda: step(left - 1))

        step(seconds)

    # -- prefs / about / close -----------------------------------------------------

    def _toggle_topmost(self) -> None:
        self._apply_topmost()
        self._persist_prefs()

    def _toggle_keep_awake(self) -> None:
        self.keep_awake.enabled = bool(self.prevent_sleep.get())
        if self.keep_awake.enabled and self.engine.is_active:
            self.keep_awake.acquire()
        elif not self.keep_awake.enabled:
            self.keep_awake.release()
        self._persist_prefs()

    def _apply_topmost(self) -> None:
        try:
            self.root.attributes("-topmost", bool(self.always_on_top.get()))
        except tk.TclError:
            pass

    def _persist_prefs(self) -> None:
        self._persist_from_ui()

    def _show_about(self) -> None:
        tray_note = "System tray is available." if tray_supported() else "Install pystray and Pillow for tray support."
        messagebox.showinfo(
            f"About {APP_NAME}",
            f"{APP_NAME} {__version__}\n\n"
            "Schedule shut down, restart, sleep, hibernate, or lock.\n"
            "Settings are saved under %APPDATA%\\SleepTimer\\.\n\n"
            f"{tray_note}\n\n"
            "Shortcuts: Enter start · Esc cancel · Ctrl+Q quit\n"
            "While running: Pause · +5 min · Cancel\n\n"
            "Safety: shut down / restart close your apps. "
            "Force-close is off by default so Windows can still ask.\n\n"
            "MIT License.",
        )

    def _persist_from_ui(self) -> None:
        s = self.settings
        try:
            s.hours = int(self.hours_var.get().strip() or "0")
        except ValueError:
            s.hours = 0
        try:
            s.minutes = int(self.mins_var.get().strip() or "30")
        except ValueError:
            s.minutes = 30
        try:
            s.seconds = int(self.secs_var.get().strip() or "0")
        except ValueError:
            s.seconds = 0
        s.action = self.action.get()
        s.mode = self.mode.get()
        parsed = self._parse_schedule(show_errors=False)
        if parsed:
            s.schedule_hour, s.schedule_minute = parsed
        s.always_on_top = bool(self.always_on_top.get())
        s.start_minimized = bool(self.start_minimized.get())
        s.close_to_tray = bool(self.close_to_tray.get())
        s.prevent_sleep_while_waiting = bool(self.prevent_sleep.get())
        s.force_close_apps = bool(self.force_close.get())
        s.sound_enabled = bool(self.sound_on.get())
        try:
            s.geometry = self.root.geometry()
        except tk.TclError:
            pass
        settings_mod.save(s)

    def _hide_to_tray(self) -> None:
        if not self._tray:
            self.root.iconify()
            return
        self.root.withdraw()

    def _show_from_tray(self) -> None:
        def show() -> None:
            try:
                self.root.deiconify()
                self.root.lift()
                self.root.focus_force()
            except tk.TclError:
                pass

        self.root.after(0, show)

    def _on_close(self) -> None:
        if self.close_to_tray.get() and self._tray and not self._quitting:
            self._persist_from_ui()
            self._hide_to_tray()
            if self.engine.is_active and self._tray:
                self._tray.notify(APP_NAME, "Still running in the tray. Cancel from the tray menu.")
            return
        self._quit_app()

    def _quit_app(self) -> None:
        if self.engine.is_active or self._os_grace_active:
            if not messagebox.askyesno(
                "Timer still running",
                "A timer is still running. Quit and cancel it?",
            ):
                return
            self._os_grace_active = False
            self.cancel_timer()
        self._quitting = True
        self.keep_awake.release()
        self._persist_from_ui()
        self._stop_tick_loop()
        if self._tray:
            try:
                self._tray.stop()
            except Exception:
                pass
            self._tray = None
        try:
            self.root.destroy()
        except tk.TclError:
            pass


def main() -> None:
    ensure_dpi_awareness()
    guard = SingleInstance()
    if not guard.is_first:
        import ctypes as _ctypes

        try:
            _ctypes.windll.user32.MessageBoxW(
                None,
                "Sleep Timer is already running.\n\nCheck the system tray.",
                APP_NAME,
                0x40,  # MB_ICONINFORMATION
            )
        except (AttributeError, OSError):
            print("Sleep Timer is already running.", file=sys.stderr)
        return
    root = tk.Tk()
    try:
        SleepTimerApp(root)
    except Exception:
        log.exception("startup failed")
        raise
    try:
        root.mainloop()
    finally:
        guard.close()
