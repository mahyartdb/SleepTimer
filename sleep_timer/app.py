"""Tkinter shell for Sleep Timer — minimal, quiet, keyboard-friendly."""

from __future__ import annotations

import math
import sys
import tkinter as tk
import winsound
from datetime import datetime, timedelta
from pathlib import Path
from typing import Literal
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
    next_occurrence,
)
from sleep_timer.tray import TrayController, tray_supported
from sleep_timer.winutil import (
    SingleInstance,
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
    PRESETS = (("15m", 0, 15), ("30m", 0, 30), ("45m", 0, 45), ("1h", 1, 0), ("1.5h", 1, 30), ("2h", 2, 0))
    MAX_DURATION = 99 * 3600 + 59 * 60 + 59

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
        self._title = APP_NAME
        self._tray: TrayController | None = None
        self._quitting = False
        self._os_grace_active = False
        self._action_buttons: dict[str, tk.Button] = {}
        self._mode_buttons: dict[str, tk.Button] = {}
        self._unavailable_actions: set[str] = set()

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
        self._refresh_action_buttons()
        self._refresh_mode_buttons()
        self.root.protocol("WM_DELETE_WINDOW", self._on_close)

        if self.settings.start_minimized and tray_supported() and self._tray:
            self.root.after(200, self._hide_to_tray)
        self._refresh_mode_panel()
        self._update_idle_preview()

    # -- window ----------------------------------------------------------

    def _configure_root(self) -> None:
        self.root.title(APP_NAME)
        self.root.resizable(False, False)
        self.root.configure(bg=theme.BG)
        enable_dark_titlebar(self.root)
        icon = resource_path("assets", "icon.ico")
        if icon.is_file():
            try:
                self.root.iconbitmap(default=str(icon))
            except tk.TclError:
                pass
        # Window is fixed-size; restore only the remembered position (+x+y).
        geo = self.settings.geometry or ""
        pos = geo[geo.index("+"):] if "+" in geo else ""
        try:
            if pos:
                self.root.geometry(pos)
            else:
                self.root.update_idletasks()
                sw, sh = self.root.winfo_screenwidth(), self.root.winfo_screenheight()
                self.root.geometry("380x470+%d+%d" % (max(0, (sw - 380) // 2), max(0, (sh - 470) // 2)))
        except tk.TclError:
            pass

    # -- ui ---------------------------------------------------------------

    def _build_ui(self) -> None:
        # shared horizontal padding; typed loosely so Tk's cnf signature is happy        # Hero: the countdown is the whole point.
        hero = tk.Frame(self.root, bg=theme.BG, padx=20)
        hero.pack(fill="x", pady=(22, 0))
        self.countdown = tk.Label(hero, text="00:00:00", font=(theme.FONT_MONO, 42),
                                  fg=theme.FG, bg=theme.BG)
        self.countdown.pack()
        self.subtitle = tk.Label(hero, text="Shut down when time is up", font=(theme.FONT_UI, 9),
                                 fg=theme.FG_DIM, bg=theme.BG)
        self.subtitle.pack(pady=(1, 0))
        self.progress = tk.Canvas(self.root, height=3, bg=theme.BG, highlightthickness=0)
        self.progress.pack(fill="x", pady=(12, 0))
        self.progress.bind("<Configure>", lambda _e: self._draw_progress())
        self._progress_frac = 0.0

        # Mode + time inputs.
        self.mode_body = tk.Frame(self.root, bg=theme.BG, padx=20)
        self.mode_body.pack(fill="x", pady=(18, 0))
        row = tk.Frame(self.mode_body, bg=theme.BG)
        srow = tk.Frame(self.mode_body, bg=theme.BG)
        self._mode_buttons = {}
        for value, text in (("countdown", "Countdown"), ("schedule", "At clock time")):
            btn = tk.Button(row, text=text, font=(theme.FONT_UI, 9),
                            fg="#c5d4e0", bg=theme.BG_BUTTON,
                            activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                            relief="flat", cursor="hand2",
                            command=lambda v=value: self._set_mode(v))
            btn.pack(side="left", fill="x", expand=True, padx=1, ipady=6)
            self._mode_buttons[value] = btn
        row.pack(fill="x")
        self._time_entries: list[tk.Entry] = []
        vcmd = self.root.register(self._validate_digits)
        counts = [("Hours", self.hours_var), ("Minutes", self.mins_var), ("Seconds", self.secs_var)]
        for i, (label, var) in enumerate(counts):
            col = tk.Frame(row, bg=theme.BG)
            col.pack(side="left", fill="x", expand=True)
            entry = tk.Entry(col, textvariable=var, width=4, font=(theme.FONT_UI, 15),
                             bg=theme.BG_INPUT, fg=theme.FG, insertbackground=theme.FG,
                             disabledbackground=theme.BG_INPUT, disabledforeground=theme.FG_DIM,
                             relief="flat", justify="center",
                             validate="key", validatecommand=(vcmd, "%P", "2"))
            entry.pack(fill="x", ipady=9, padx=4, side="left")
            tk.Label(col, text=label, font=(theme.FONT_UI, 8), fg=theme.FG_DIM,
                     bg=theme.BG).pack(side="left", padx=(0, 4))
            entry.bind("<KeyRelease>", lambda _e: self._update_idle_preview())
            entry.bind("<FocusOut>", lambda _e: self._clamp_time_entries())
            entry.bind("<FocusIn>", lambda e: e.widget.select_range(0, "end"))
            self._time_entries.append(entry)
            if i in (0, 1):
                tk.Label(row, text=":", font=(theme.FONT_MONO, 14), fg=theme.FG_DIM,
                         bg=theme.BG).pack(side="left")

        for var, end in ((self.sched_hour, False), (self.sched_min, True)):
            entry = tk.Entry(srow, textvariable=var, width=4, font=(theme.FONT_UI, 15),
                             bg=theme.BG_INPUT, fg=theme.FG, insertbackground=theme.FG,
                             disabledbackground=theme.BG_INPUT, disabledforeground=theme.FG_DIM,
                             relief="flat", justify="center",
                             validate="key", validatecommand=(vcmd, "%P", "2"))
            entry.pack(side="left", ipady=9, padx=4)
            entry.bind("<KeyRelease>", lambda _e: self._update_idle_preview())
            entry.bind("<FocusOut>", lambda _e: self._clamp_schedule_entries())
            entry.bind("<FocusIn>", lambda e: e.widget.select_range(0, "end"))
            self._time_entries.append(entry)
        tk.Label(srow, text="  24-hour · tomorrow if passed", font=(theme.FONT_UI, 8),
                 fg=theme.FG_DIM, bg=theme.BG).pack(side="left")

        self._countdown_row = row
        self._sched_row = srow

        # Chips: presets for countdown, quick times for schedule.
        self.chips = tk.Frame(self.root, bg=theme.BG, padx=20)
        self.chips.pack(fill="x", pady=(12, 0))
        self._chip_buttons: list[tk.Button] = []
        self.countdown_chips = tk.Frame(self.chips, bg=theme.BG)
        self.countdown_chips.pack(fill="x")
        for (label, h, m) in self.PRESETS:
            btn = self._chip(self.countdown_chips, label, lambda hh=h, mm=m: self._apply_preset(hh, mm))
            btn.pack(side="left", fill="x", expand=True, padx=2, ipady=6)
            self._chip_buttons.append(btn)
        self._quick_buttons: list[tk.Button] = []
        self.schedule_chips = tk.Frame(self.chips, bg=theme.BG)
        for (label, hh, mm) in (("+1h", None, 60), ("+2h", None, 120), ("23:00", 23, 0), ("07:00", 7, 0)):
            def apply(h=hh, m=mm) -> None:
                if h is None:
                    t = datetime.now() + timedelta(minutes=m)
                    h, m = t.hour, t.minute
                self._apply_schedule_quick(h, m)
            btn = self._chip(self.schedule_chips, label, apply)
            btn.pack(side="left", fill="x", expand=True, padx=2, ipady=6)
            self._quick_buttons.append(btn)
        # Action: one row of pills.
        tk.Label(self.root, text="WHEN TIME IS UP", font=(theme.FONT_UI, 8, "bold"),
                 fg=theme.FG_DIM, bg=theme.BG, padx=20).pack(anchor="w", pady=(20, 4))
        actions_row = tk.Frame(self.root, bg=theme.BG, padx=20)
        actions_row.pack(fill="x")
        hibernate_ok = power.is_hibernate_available()
        for key in power.ACTION_ORDER:
            state: Literal["normal", "disabled"] = "normal"
            if key == "hibernate" and not hibernate_ok:
                state = "disabled"
                self._unavailable_actions.add(key)
            btn = self._chip(actions_row, power.ACTION_ICONS.get(key, "") + " " + power.ACTIONS[key].label,
                             lambda k=key: self._select_action(k), state=state)
            btn.config(fg=theme.FG_DIM if state == "disabled" else "#c5d4e0")
            btn.pack(side="left", fill="x", expand=True, padx=2, ipady=8)
            self._action_buttons[key] = btn
        if self.action.get() in self._unavailable_actions:
            # Saved action disappeared: fall back to sleep, never silently
            # to a destructive action.
            self.action.set("sleep")

        # Controls.
        self.start_btn = tk.Button(self.root, text="Start", font=(theme.FONT_UI_SEMIBOLD, 12),
                                   fg="#ffffff", bg=theme.ACCENT_DEEP,
                                   activebackground=theme.ACCENT, activeforeground="#0b1220",
                                   relief="flat", cursor="hand2", command=self.start_timer, padx=20)
        self.start_btn.pack(fill="x", ipady=10, pady=(18, 0))
        self.running_row = tk.Frame(self.root, bg=theme.BG, padx=20)
        self.pause_btn = tk.Button(self.running_row, text="Pause", font=(theme.FONT_UI_SEMIBOLD, 11),
                                   fg=theme.FG, bg=theme.BG_BUTTON,
                                   activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                                   relief="flat", cursor="hand2", command=self.toggle_pause)
        self.pause_btn.pack(side="left", fill="x", expand=True, ipady=9, padx=(0, 3))
        self.extend_btn = tk.Button(self.running_row, text="+5 min", font=(theme.FONT_UI_SEMIBOLD, 11),
                                    fg=theme.FG, bg=theme.BG_BUTTON,
                                    activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                                    relief="flat", cursor="hand2", command=self.extend_five)
        self.extend_btn.pack(side="left", fill="x", expand=True, ipady=9, padx=3)
        self.cancel_btn = tk.Button(self.running_row, text="Cancel", font=(theme.FONT_UI_SEMIBOLD, 11),
                                    fg="#fff", bg=theme.DANGER_BG,
                                    activebackground="#522e2e", activeforeground="#fff",
                                    relief="flat", cursor="hand2", command=self.cancel_timer)
        self.cancel_btn.pack(side="left", fill="x", expand=True, ipady=9, padx=(3, 0))

        self.status = tk.Label(self.root, text="Ready", font=(theme.FONT_UI, 8),
                               fg=theme.FG_DIM, bg=theme.BG, padx=20)
        self.status.pack(anchor="w", pady=(8, 4))

        footer = tk.Frame(self.root, bg=theme.BG, padx=20)
        footer.pack(fill="x", pady=(0, 10))
        tk.Button(footer, text="Options", font=(theme.FONT_UI, 8), fg=theme.FG_MUTED, bg=theme.BG,
                  activebackground=theme.BG, activeforeground=theme.FG, relief="flat",
                  cursor="hand2", command=self._show_options).pack(side="left")
        tk.Label(footer, text=f"v{__version__}", font=(theme.FONT_UI, 8),
                 fg=theme.FG_DIM, bg=theme.BG).pack(side="right")

    def _chip(self, parent, text: str, command,
              state: Literal["normal", "active", "disabled"] = "normal") -> tk.Button:
        return tk.Button(parent, text=text, font=(theme.FONT_UI, 9), state=state,
                         fg="#c5d4e0", bg=theme.BG_BUTTON,
                         activebackground=theme.BG_BUTTON_HOVER, activeforeground=theme.FG,
                         relief="flat", cursor="hand2", command=command)

    # -- input helpers --------------------------------------------------------

    def _validate_digits(self, proposed: str, maxlen: str) -> bool:
        try:
            n = int(maxlen)
        except ValueError:
            n = 2
        return proposed == "" or (proposed.isdigit() and len(proposed) <= n)

    def _clamp_time_entries(self) -> None:
        self.hours_var.set(self._clamp_num(self.hours_var.get(), 0, 99, 0))
        self.mins_var.set(self._clamp_num(self.mins_var.get(), 0, 99, 0))
        self.secs_var.set(self._clamp_num(self.secs_var.get(), 0, 99, 0))
        total = self._parse_duration(show_errors=False)
        if total:
            self._write_duration(total)
        self._update_idle_preview()

    def _write_duration(self, total: int) -> None:
        """Carry overflow (90 min, 90 s) into the larger field."""
        hours, rem = divmod(max(0, total), 3600)
        mins, secs = divmod(rem, 60)
        self.hours_var.set(str(hours))
        self.mins_var.set(str(mins))
        self.secs_var.set(str(secs))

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
        self.root.bind("<space>", self._on_space)
        self.root.bind("<Control-s>", lambda _e: self.start_timer())
        self.root.bind("<Control-q>", lambda _e: self._quit_app())

    def _on_space(self, event) -> str | None:
        if isinstance(event.widget, (tk.Entry, tk.Button)):
            return None
        if self.engine.is_active and not self._os_grace_active:
            self.toggle_pause()
            return "break"
        return None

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
        self._refresh_mode_panel()
        self._refresh_mode_buttons()
        self._update_idle_preview()

    def _refresh_mode_buttons(self) -> None:
        for value, btn in self._mode_buttons.items():
            active = value == self.mode.get()
            btn.config(bg=theme.ACCENT_DEEP if active else theme.BG_BUTTON,
                       fg=theme.FG if active else "#c5d4e0")

    def _refresh_action_buttons(self) -> None:
        current = self.action.get()
        for key, btn in self._action_buttons.items():
            if key in self._unavailable_actions:
                continue
            active = key == current
            btn.config(bg=theme.ACCENT_DEEP if active else theme.BG_BUTTON,
                       fg=theme.FG if active else "#c5d4e0")

    def _select_action(self, key: str) -> None:
        if self.engine.is_active:
            return
        self.action.set(key)
        self._refresh_action_buttons()
        self._update_idle_preview()

    def _refresh_mode_panel(self) -> None:
        is_sched = self.mode.get() == "schedule"
        show, hide = (self._sched_row, self._countdown_row) if is_sched else (self._countdown_row, self._sched_row)
        chips_on, chips_off = (self.schedule_chips, self.countdown_chips) if is_sched else (self.countdown_chips, self.schedule_chips)
        hide.pack_forget()
        chips_off.pack_forget()
        show.pack(fill="x", pady=(8, 0))
        chips_on.pack(fill="x")
        self._refresh_mode_buttons()

    def _apply_preset(self, hours: int, minutes: int) -> None:
        if self.engine.is_active:
            return
        self.hours_var.set(str(hours))
        self.mins_var.set(str(minutes))
        self.secs_var.set("0")
        if self.mode.get() != "countdown":
            self.mode.set("countdown")
            self._refresh_mode_panel()
        self._update_idle_preview()

    def _apply_schedule_quick(self, hh: int, mm: int) -> None:
        if self.engine.is_active:
            return
        self.sched_hour.set(f"{hh:02d}")
        self.sched_min.set(f"{mm:02d}")
        if self.mode.get() != "schedule":
            self.mode.set("schedule")
            self._refresh_mode_panel()
        self._update_idle_preview()

    # -- idle preview ----------------------------------------------------------

    def _update_idle_preview(self) -> None:
        if self.engine.is_active:
            return
        self._progress_frac = 0.0
        self._draw_progress()
        action_text = power.action_label(self.action.get()).lower()
        if self.mode.get() == "schedule":
            parsed = self._parse_schedule()
            if parsed is None:
                self.countdown.config(text="--:--:--", fg=theme.FG_DIM)
                self.subtitle.config(text="Enter hour 0–23 and minute 0–59")
                self._set_status("Ready")
                return
            hour, minute = parsed
            target, secs = self._schedule_plan(hour, minute)
            self.countdown.config(text=format_hms(secs), fg=theme.FG)
            self.subtitle.config(text=f"{power.action_label(self.action.get())} at {self._when_label(target)}")
            self._set_status(f"Ready · {action_text}")
            return
        total = self._parse_duration(show_errors=False)
        if total is None:
            self.countdown.config(text="00:00:00", fg=theme.FG_DIM)
            self.subtitle.config(text="")
            self._set_status("Ready")
            return
        self.countdown.config(text=format_hms(total), fg=theme.FG)
        ends = datetime.now() + timedelta(seconds=total)
        self.subtitle.config(
            text=f"{power.action_label(self.action.get())} at {self._when_label(ends, with_seconds=True)}")
        self._set_status(f"Ready · {action_text}")

    def _schedule_plan(self, hour: int, minute: int) -> tuple[datetime, int]:
        now = datetime.now()
        target = next_occurrence(hour, minute, now=now)
        return target, max(1, math.ceil((target - now).total_seconds()))

    @staticmethod
    def _when_label(target: datetime, *, with_seconds: bool = False) -> str:
        text = target.strftime("%H:%M:%S" if with_seconds else "%H:%M")
        days = (target.date() - datetime.now().date()).days
        if days == 1:
            return f"{text} tomorrow"
        if days > 1:
            return f"{text} {target:%a}"
        return text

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
        if min(hours, mins, secs) < 0:
            if show_errors:
                messagebox.showerror("Invalid time", "Time cannot be negative.")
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
        if total > self.MAX_DURATION:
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
        target: datetime | None = None
        if mode == "schedule":
            parsed = self._parse_schedule(show_errors=True)
            if parsed is None:
                return
            hour, minute = parsed
            target, total = self._schedule_plan(hour, minute)
            if total < 5:
                if not messagebox.askyesno("Very soon", f"That time is only {total}s away.\n\nStart anyway?"):
                    return
            summary = f"Your PC will {spec.label.lower()} at {self._when_label(target)} (in {format_hms(total)})."
        else:
            total = self._parse_duration(show_errors=True)
            if total is None:
                return
            self._write_duration(total)
            hour = minute = 0
            if total < 5:
                if not messagebox.askyesno("Very short timer", f"Only {total}s — start anyway?"):
                    return
            summary = f"Your PC will {spec.label.lower()} in {format_hms(total)}."
        if warn:
            summary += f"\n\nNote: {warn}"
        if spec.irreversible:
            summary += "\n\nUnsaved work will be lost!" if not self.force_close.get() else \
                "\n\nForce-close is ON: unsaved work will be lost!"

        if not messagebox.askyesno("Confirm timer", f"{summary}\n\nStart the timer?"):
            return

        if target is not None and datetime.now() >= target:
            messagebox.showinfo("Time passed",
                                "That time passed while the dialog was open.\nPick a time a little further out.")
            self._update_idle_preview()
            return

        self._persist_from_ui()
        self._beeped_for = None
        self._last_shown_second = None

        try:
            if mode == "schedule" and target is not None:
                self.engine.start_schedule(
                    hour, minute, action_key,
                    target=target,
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
        self._set_status("Running")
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
            self.pause_btn.config(text="Pause")
            log.info("timer resumed")
        else:
            if self.engine.state is not TimerState.RUNNING:
                return  # don't pause during final local grace
            self.engine.pause()
            self.pause_btn.config(text="Resume")
            log.info("timer paused")

    def extend_five(self) -> None:
        if not self.engine.is_active or self._os_grace_active:
            return
        if self.engine.state is TimerState.LOCAL_GRACE:
            return
        try:
            if self.engine.extend(300):
                self._beeped_for = None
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
        self._set_title()
        if was_active:
            self._set_status("Cancelled · PC will stay on")
            if self._tray:
                self._tray.set_active(False)
                self._tray.set_title(APP_NAME)
                self._tray.notify(APP_NAME, "Timer cancelled.")
            log.info("timer cancelled")
        self._update_idle_preview()

    def _set_running_ui(self, running: bool) -> None:
        if running:
            self.start_btn.pack_forget()
            self.running_row.pack(fill="x", pady=(18, 0))
            self.pause_btn.config(text="Pause")
        else:
            self.running_row.pack_forget()
            self.start_btn.pack(fill="x", ipady=10, pady=(18, 0))
        try:
            self.pause_btn.config(state="normal")
            self.extend_btn.config(state="normal")
        except tk.TclError:
            pass
        state: Literal["normal", "disabled"] = "disabled" if running else "normal"
        for entry in getattr(self, "_time_entries", []):
            try:
                entry.config(state=state)
            except tk.TclError:
                pass
        for btn in (*self._action_buttons.values(), *self._mode_buttons.values(),
                    *self._chip_buttons, *self._quick_buttons):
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
        label = power.action_label(info.action_key).lower()
        if info.paused:
            self.countdown.config(fg=theme.FG_DIM)
            self.subtitle.config(text="Paused")
            self._set_status("Paused")
        elif info.state is TimerState.LOCAL_GRACE:
            self.countdown.config(fg=theme.DANGER)
            self.subtitle.config(fg=theme.DANGER, text=f"{label} very soon — Cancel still works")
            self._set_status("Final warning", theme.DANGER)
            self._maybe_beep(info.remaining_seconds)
            try:
                self.pause_btn.config(state="disabled")
                self.extend_btn.config(state="disabled")
            except tk.TclError:
                pass
        elif info.in_warn_window:
            self.countdown.config(fg=theme.WARN)
            self.subtitle.config(fg=theme.WARN, text=f"{label} — {format_hms_compact(info.remaining_seconds)} left")
            self._set_status("Running", theme.WARN)
            self._maybe_beep(info.remaining_seconds)
        else:
            self.countdown.config(fg=theme.FG)
            self.subtitle.config(fg=theme.FG_DIM,
                                 text=f"{label} at {self._when_label(self.engine.ends_at, with_seconds=True)}" if self.engine.ends_at else label)
            self._set_status("Running")
        self._set_title(("Paused · " if info.paused else "") + format_hms(info.remaining_seconds))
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

    def _set_status(self, text: str, fg: str = theme.FG_DIM) -> None:
        try:
            self.status.config(text=text, fg=fg)
        except tk.TclError:
            pass

    def _set_title(self, text: str = "") -> None:
        title = f"{text} — {APP_NAME}" if text else APP_NAME
        if title == self._title:
            return
        self._title = title
        try:
            self.root.title(title)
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
            try:
                self.root.bell()
            except tk.TclError:
                pass

    # -- fire ---------------------------------------------------------------------

    def _on_fire(self, action_key: str) -> None:
        self._stop_tick_loop()
        self.keep_awake.release()
        self._set_running_ui(False)
        self._set_title()
        if self._tray:
            self._tray.set_active(False)
            self._tray.set_title(APP_NAME)
        force = bool(self.force_close.get())
        log.info("timer fired action=%s force=%s", action_key, force)
        try:
            ok, message = power.execute(action_key, force=force)
        except Exception as exc:
            log.exception("power action crashed")
            ok, message = False, str(exc)
        if not ok:
            self._show_from_tray()
            self._set_status("Action failed", theme.DANGER)
            messagebox.showerror("Action failed", message)
            self._update_idle_preview()
            return
        label = power.action_label(action_key)
        if action_key in ("shutdown", "restart"):
            self._show_from_tray()
            grace = power.ACTIONS[action_key].os_grace_seconds
            self._watch_os_grace(grace, label)
            if self._tray:
                self._tray.notify(APP_NAME, f"{label} in {grace}s. Cancel to abort.")
        else:
            self._set_status(f"{label} sent")
            if self._tray:
                self._tray.notify(APP_NAME, f"{label} triggered.")
            self._update_idle_preview()

    def _watch_os_grace(self, seconds: int, label: str) -> None:
        """Keep Cancel armed for the OS abort window after shutdown/restart."""
        self._os_grace_active = True
        self._set_running_ui(True)
        try:
            self.pause_btn.config(state="disabled")
            self.extend_btn.config(state="disabled")
        except tk.TclError:
            pass

        def step(left: int) -> None:
            if self._quitting or not getattr(self, "_os_grace_active", False):
                return
            self._set_status(f"{label} queued · Cancel aborts ({left}s)", theme.DANGER)
            self._set_title(f"{label} in {left}s")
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
                self._set_title()
                self._update_idle_preview()
                return
            self.root.after(1000, lambda: step(left - 1))

        step(seconds)

    # -- options / close -----------------------------------------------------

    def _show_options(self) -> None:
        if getattr(self, "_options_win", None) is not None:
            try:
                self._options_win.focus_force()
            except tk.TclError:
                pass
            return
        win = tk.Toplevel(self.root)
        self._options_win = win
        win.title("Options")
        win.configure(bg=theme.BG)
        win.resizable(False, False)
        win.transient(self.root)
        win.grab_set()
        body = tk.Frame(win, bg=theme.BG, padx=20, pady=16)
        body.pack(fill="both", expand=True)
        items = (
            ("Always on top", self.always_on_top, self._toggle_topmost),
            ("Close to tray", self.close_to_tray, self._persist_prefs),
            ("Start minimized", self.start_minimized, self._persist_prefs),
            ("Keep PC awake while waiting", self.prevent_sleep, self._toggle_keep_awake),
            ("Force close apps on shutdown/restart", self.force_close, self._persist_prefs),
            ("Warning sounds", self.sound_on, self._persist_prefs),
        )
        for text, var, cmd in items:
            tk.Checkbutton(body, text=text, variable=var, command=cmd,
                           font=(theme.FONT_UI, 10), fg="#c5d4e0", bg=theme.BG,
                           activebackground=theme.BG, activeforeground=theme.FG,
                           selectcolor=theme.BG_INPUT, cursor="hand2", anchor="w")\
                .pack(fill="x", pady=3)
        tk.Label(body, text="Force close adds /f to shutdown/restart: Windows won't wait\n"
                            "for unsaved work. Off = safer.",
                 font=(theme.FONT_UI, 8), fg=theme.FG_DIM, bg=theme.BG, justify="left")\
            .pack(anchor="w", fill="x", pady=(8, 10))
        tk.Button(body, text="Done", font=(theme.FONT_UI_SEMIBOLD, 10), fg=theme.FG,
                  bg=theme.BG_BUTTON, activebackground=theme.BG_BUTTON_HOVER,
                  activeforeground=theme.FG, relief="flat", cursor="hand2",
                  command=win.destroy).pack(fill="x", ipady=6)
        win.update_idletasks()
        x = self.root.winfo_rootx() + (self.root.winfo_width() - win.winfo_width()) // 2
        y = self.root.winfo_rooty() + (self.root.winfo_height() - win.winfo_height()) // 2
        win.geometry(f"+{max(0, x)}+{max(0, y)}")

        def destroy() -> None:
            self._options_win = None

        win.protocol("WM_DELETE_WINDOW", destroy)
        win.bind("<Escape>", lambda _e: destroy())
        win.bind("<Return>", lambda _e: destroy())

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

    def _persist_from_ui(self) -> None:
        s = self.settings
        total = self._parse_duration(show_errors=False)
        if total:
            s.hours, rem = divmod(total, 3600)
            s.minutes, s.seconds = divmod(rem, 60)
        else:
            s.hours, s.minutes, s.seconds = 0, 30, 0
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
            if not messagebox.askyesno("Timer still running", "A timer is still running. Quit and cancel it?"):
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
