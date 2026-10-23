"""Windows power actions. Guards and errors live at this OS boundary.

Windows quirks handled here (see README "Windows edge cases"):
- Sleep/Lock go through real Win32 APIs via ctypes, NOT rundll32 hacks.
  ``rundll32 powrprof.dll,SetSuspendState`` mis-parses its arguments and
  hibernates when hibernate is enabled; ``rundll32 user32.dll,LockWorkStation``
  uses the wrong calling convention and trips EDR heuristics.
- ``shutdown /a`` exit codes are unreliable; idempotency is detected by
  parsing the 1116 message text instead.
- Hibernate detection is registry-first (works on non-English Windows where
  ``powercfg /a`` output is localized), powercfg-second, default-True.
- Shutdown/restart support an optional ``/f`` force flag; default is graceful
  so "this app is preventing shutdown" can still appear — the caller decides.
"""

from __future__ import annotations

import ctypes
import os
import shutil
import subprocess
import winreg
from dataclasses import dataclass
from typing import Callable


@dataclass(frozen=True)
class ActionSpec:
    key: str
    label: str
    hint: str
    irreversible: bool
    # Local app grace before the OS call (sleep/hibernate/lock final warning).
    # Shutdown/restart use the OS /t grace instead.
    local_grace_seconds: int
    # Extra OS abort window for shutdown/restart via shutdown /a.
    os_grace_seconds: int


ACTIONS: dict[str, ActionSpec] = {
    "shutdown": ActionSpec("shutdown", "Shut down", "Closes apps · full power off", True, 0, 20),
    "restart": ActionSpec("restart", "Restart", "Closes apps · reboots", True, 0, 20),
    "sleep": ActionSpec("sleep", "Sleep", "Instant-on · RAM stays powered", False, 15, 0),
    "hibernate": ActionSpec("hibernate", "Hibernate", "Zero power · restores session", False, 15, 0),
    "lock": ActionSpec("lock", "Lock screen", "Keeps everything running", False, 5, 0),
}

ACTION_ORDER = ("shutdown", "restart", "sleep", "hibernate", "lock")

ACTION_ICONS = {
    "shutdown": "\u23fb",
    "restart": "\u21bb",
    "sleep": "\u263e",
    "hibernate": "\u2744",
    "lock": "\U0001f512",
}


def action_label(key: str) -> str:
    spec = ACTIONS.get(key)
    return spec.label if spec else key


def shutdown_exe() -> str | None:
    """Absolute path to Windows' own shutdown.exe.

    Never trust PATH or the working directory: a stray shutdown.exe next to
    the app would otherwise run as us.
    """
    system_root = os.environ.get("SystemRoot") or r"C:\Windows"
    trusted = os.path.join(system_root, "System32", "shutdown.exe")
    if os.path.isfile(trusted):
        return trusted
    return shutil.which("shutdown")


# -- capability checks ----------------------------------------------------


def is_hibernate_available() -> bool:
    """Best-effort hibernate check. Returns True when unsure.

    Order: registry flag (locale-independent) -> powercfg parse -> True.
    """
    reg = _hibernate_registry_flag()
    if reg is False:
        return False
    if reg is True:
        # Registry says enabled, but powercfg may still report the S4 state
        # as unavailable (e.g. VMs, reduced hiber type). Confirm when possible.
        cfg = _powercfg_hibernate_available()
        return True if cfg is None else cfg
    cfg = _powercfg_hibernate_available()
    return True if cfg is None else cfg


def _hibernate_registry_flag() -> bool | None:
    """Read HKLM\\...\\Power\\HibernateEnabled. None when unreadable."""
    try:
        with winreg.OpenKey(
            winreg.HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Power",
            0,
            winreg.KEY_READ,
        ) as key:
            value, _kind = winreg.QueryValueEx(key, "HibernateEnabled")
            return bool(int(value))
    except OSError:
        return None
    except (ValueError, TypeError):
        return None


def _powercfg_hibernate_available() -> bool | None:
    """Parse powercfg /a. None when unsure (localized output, errors)."""
    try:
        result = subprocess.run(
            ["powercfg", "/a"],
            capture_output=True,
            text=True,
            timeout=8,
            creationflags=_no_window(),
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    text = (result.stdout or "") + (result.stderr or "")
    lower = text.lower()
    # Match English + common Latin roots; other locales fall through to None.
    if "hibernat" not in lower and "hiberfil" not in lower:
        return None
    not_avail = lower.find("not available")
    if not_avail == -1:
        # No "not available" section at all -> assume fine.
        return True
    hib_pos = lower.find("hibernat", not_avail)
    if hib_pos == -1:
        return True
    avail_again = lower.find("available", not_avail + len("not available"))
    # If hibernate appears in the not-available block before the next
    # "available" heading, it is unavailable.
    if avail_again != -1 and hib_pos > avail_again:
        return True
    # Double-check it is not ALSO listed under an available section later.
    avail_section = lower.find("the following sleep states are available")
    if avail_section != -1 and lower.find("hibernat", avail_section) != -1:
        return True
    return False


def preflight_check(action_key: str) -> tuple[bool, str]:
    """Early warnings before the timer starts. (ok, message)."""
    if action_key == "hibernate" and not is_hibernate_available():
        return False, (
            "Hibernate looks disabled on this PC.\n\n"
            "Try Sleep instead, or run as Administrator:\n"
            "powercfg /hibernate on"
        )
    if action_key in ("shutdown", "restart") and shutdown_exe() is None:
        return False, "Could not find shutdown.exe on this PC. Windows may be damaged."
    if action_key == "sleep" and _is_modern_standby_only():
        return True, (
            "This PC uses Modern Standby (S0): Sleep may behave like a light "
            "doze and wake quickly. Hibernate or Shut down are more thorough."
        )
    return True, ""


def _is_modern_standby_only() -> bool:
    """True when S3 sleep is unavailable (Modern Standby S0 only)."""
    try:
        result = subprocess.run(
            ["powercfg", "/a"],
            capture_output=True,
            text=True,
            timeout=8,
            creationflags=_no_window(),
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    lower = ((result.stdout or "") + (result.stderr or "")).lower()
    if "standby (s0" in lower and "s3" in lower:
        # S0 present while S3 listed as unavailable.
        s3_pos = lower.find("s3")
        not_avail = lower.find("not available")
        return not_avail != -1 and s3_pos > not_avail
    return False


# -- abort ----------------------------------------------------------------


def abort_pending_shutdown() -> bool:
    """Abort a pending shutdown/restart. Idempotent: True when none pending."""
    exe = shutdown_exe()
    if exe is None:
        return False
    try:
        result = subprocess.run(
            [exe, "/a"],
            capture_output=True,
            text=True,
            creationflags=_no_window(),
            timeout=10,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    if result.returncode == 0:
        return True
    # shutdown.exe returns nonzero with "Unable to abort... (1116)" when
    # nothing is pending — that is success for our purposes. Exit codes vary
    # across builds, so match the message, not the code.
    blob = ((result.stdout or "") + "\n" + (result.stderr or "")).lower()
    if "1116" in blob or "no shutdown" in blob or "no restart" in blob:
        return True
    return False


# -- execute ---------------------------------------------------------------


def execute(action_key: str, *, force: bool = False) -> tuple[bool, str]:
    """Run the power action. Returns (ok, message)."""
    spec = ACTIONS.get(action_key)
    if spec is None:
        return False, f"Unknown action: {action_key}"

    runners: dict[str, Callable[[bool], tuple[bool, str]]] = {
        "shutdown": _shutdown,
        "restart": _restart,
        "sleep": _sleep,
        "hibernate": _hibernate,
        "lock": _lock,
    }
    try:
        return runners[action_key](force)
    except OSError as exc:
        return False, f"Could not {spec.label.lower()}: {exc}"


def _shutdown(force: bool) -> tuple[bool, str]:
    grace = ACTIONS["shutdown"].os_grace_seconds
    args = ["/s", "/t", str(grace), "/c", "Sleep Timer: shutting down."]
    if force:
        args.append("/f")
    return _run_shutdown(args)


def _restart(force: bool) -> tuple[bool, str]:
    grace = ACTIONS["restart"].os_grace_seconds
    args = ["/r", "/t", str(grace), "/c", "Sleep Timer: restarting."]
    if force:
        args.append("/f")
    return _run_shutdown(args)


def _run_shutdown(args: list[str]) -> tuple[bool, str]:
    exe = shutdown_exe()
    if exe is None:
        return False, "Could not find shutdown.exe on this PC."
    try:
        result = subprocess.run(
            [exe, *args],
            capture_output=True,
            text=True,
            creationflags=_no_window(),
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return False, f"Could not run shutdown: {exc}"
    if result.returncode != 0:
        err = (result.stderr or result.stdout or "").strip() or f"exit {result.returncode}"
        if "1190" in err or "in use" in err.lower():
            err += "\n\nAnother shutdown is already scheduled. Cancel it first."
        if "privilege" in err.lower() or "1314" in err:
            err += "\n\nWindows denied the shutdown privilege. Try running as Administrator."
        return False, err
    secs = args[args.index("/t") + 1] if "/t" in args else "?"
    return True, f"Windows will complete the action in {secs} seconds. Cancel aborts it."


def _sleep(_force: bool = False) -> tuple[bool, str]:
    """Suspend via Win32 API. No force semantics for sleep."""
    try:
        windll = ctypes.windll  # type: ignore[attr-defined]
    except AttributeError:
        return _sleep_fallback()
    try:
        # BOOL SetSuspendState(BOOLEAN bHibernate, BOOLEAN bForceCritical,
        #                      BOOLEAN bDisableWakeEvent)
        res = windll.powrprof.SetSuspendState(False, True, False)
    except OSError as exc:
        return False, f"Could not sleep: {exc}"
    if not res:
        err = ctypes.get_last_error() if hasattr(ctypes, "get_last_error") else 0
        return (
            False,
            "Windows refused to sleep"
            + (f" (error {err})" if err else "")
            + ".\n\nPossible causes: a media app is blocking sleep, "
              "group policy forbids it, or this PC uses Modern Standby.",
        )
    return True, "Sleep requested."


def _sleep_fallback() -> tuple[bool, str]:
    try:
        subprocess.run(
            ["rundll32.exe", "powrprof.dll,SetSuspendState", "0,1,0"],
            check=False,
            creationflags=_no_window(),
        )
    except OSError as exc:
        return False, f"Could not sleep: {exc}"
    return True, "Sleep requested."


def _hibernate(_force: bool = False) -> tuple[bool, str]:
    if not is_hibernate_available():
        return False, (
            "Hibernate is not available on this PC.\n\n"
            "Enable it with (as Administrator): powercfg /hibernate on"
        )
    exe = shutdown_exe()
    if exe is not None:
        try:
            result = subprocess.run(
                [exe, "/h"],
                capture_output=True,
                text=True,
                creationflags=_no_window(),
                timeout=15,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            return False, f"Could not hibernate: {exc}"
        if result.returncode == 0:
            return True, "Hibernate requested."
        err = (result.stderr or result.stdout or "").strip()
        # Fall through to the API attempt before giving up.
        api_ok, api_msg = _hibernate_via_api()
        if api_ok:
            return True, "Hibernate requested."
        detail = err or api_msg
        return False, detail or "Hibernate failed."
    return _hibernate_via_api()


def _hibernate_via_api() -> tuple[bool, str]:
    try:
        windll = ctypes.windll  # type: ignore[attr-defined]
    except AttributeError:
        return False, "No shutdown.exe and no Win32 API available."
    try:
        res = windll.powrprof.SetSuspendState(True, True, False)
    except OSError as exc:
        return False, f"Could not hibernate: {exc}"
    if not res:
        return False, "Windows refused to hibernate. Is hibernation enabled?"
    return True, "Hibernate requested."


def _lock(_force: bool = False) -> tuple[bool, str]:
    """Lock via Win32 API (correct calling convention, EDR-friendly)."""
    try:
        windll = ctypes.windll  # type: ignore[attr-defined]
    except AttributeError:
        return _lock_fallback()
    try:
        res = windll.user32.LockWorkStation()
    except OSError as exc:
        return False, f"Could not lock: {exc}"
    if not res:
        return False, (
            "Windows refused to lock (already locked, no interactive session, "
            "or not on the interactive desktop)."
        )
    return True, "Screen locked."


def _lock_fallback() -> tuple[bool, str]:
    try:
        subprocess.run(
            ["rundll32.exe", "user32.dll,LockWorkStation"],
            check=False,
            creationflags=_no_window(),
        )
    except OSError as exc:
        return False, f"Could not lock: {exc}"
    return True, "Screen locked."


def _no_window() -> int:
    # CREATE_NO_WINDOW — hide console flashes on pythonw / packaged exe.
    return getattr(subprocess, "CREATE_NO_WINDOW", 0)
