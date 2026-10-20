# Sleep Timer for Windows

Set a countdown or a clock time, then go to sleep. Sleep Timer shuts down, restarts, sleeps, hibernates, or locks your Windows PC when time is up.

**Version:** 1.1.0
**OS:** Windows 10 or 11

## Safety

Shut down and restart close your apps. Save your work first. Cancel (Esc) aborts a running timer and calls `shutdown /a` if Windows is in its final grace window. Sleep, hibernate, and lock are milder, but still interrupt what you are doing.

Force-close (`/f`) is **off** by default, so Windows can still show "this app is preventing shutdown" and block the power action. Turn it on in Preferences only if you mean it.

## Run from source

1. Install [Python 3.10+](https://www.python.org/downloads/) and tick **Add python.exe to PATH**.
2. Open a terminal in this folder and install dependencies:

```bat
pip install -r requirements.txt
```

3. Start the app:

```bat
python -m sleep_timer
```

Or double-click `Start Sleep Timer.bat`.

Run the behavior checks (no GUI needed):

```bat
python scripts\smoke_test.py
```

## Build a standalone .exe

You need Python on the build machine. End users of the `.exe` do not.

```bat
build.bat
```

The executable is written to `dist\SleepTimer.exe`. Copy that file (and nothing else) to another PC if you want. The exe carries file-version info and runs `asInvoker` (no admin required).

Manual steps if you prefer them:

```bat
pip install -r requirements-build.txt
python scripts\make_icon.py
python -m PyInstaller --noconfirm SleepTimer.spec
```

## Features

- Countdown with hour/minute/**second** fields and quick presets
- Clock-time mode (next occurrence of HH:MM today or tomorrow) + quick chips (+1h, +2h, 23:00, 07:00)
- Actions: shut down, restart, sleep, hibernate, lock screen — as cards with plain-English hints
- Live countdown, ends-at time, progress bar, status pill (Ready / Running / Warning / Final warning / Paused)
- Warn coloring + beeps in the last minute (mutable PCs still get a visual flash + `root.bell()`)
- Final grace before sleep/hibernate/lock; OS abort window for shut down/restart
- Pause / resume and **+5 min** extend while running
- Cancel / Esc, including `shutdown /a`
- System tray (close to tray, start minimized, tray Cancel/Quit, Cancel disabled while idle)
- Always-on-top, start-minimized, and close-to-tray preferences
- **Keep PC awake while waiting** (holds `ES_SYSTEM_REQUIRED` so idle sleep doesn't eat your timer; screen may still turn off)
- **Force close apps** option (adds `/f` to shutdown/restart)
- Last-used settings saved under `%APPDATA%\SleepTimer\settings.json` (atomic writes, corrupt-file backup)
- Diagnostics log at `%LOCALAPPDATA%\SleepTimer\sleep_timer.log`
- Single-instance guard (a second launch points at the tray instead of double-scheduling a shutdown)
- DPI-aware crisp text on 125/150/200% scaling + dark title bar on Win 10/11
- Confirm before start (louder for irreversible actions); blocks double-start
- Digit-only inputs with clamping; off-screen geometry restore is clamped to the current monitor
- Keyboard: Enter start, Esc cancel, Ctrl+Q quit
- About dialog with version

## Screenshots

Add screenshots here when you publish (main window idle, timer running, tray menu).

Suggested captures:

1. Main window with a 30-minute countdown selected
2. Warning state in the last minute
3. Tray icon and context menu

## Project layout

```
sleep_timer/          application package
  app.py              Tkinter UI
  actions.py          Win32 power actions (ctypes, not rundll32)
  timer.py            monotonic countdown + wall-clock schedule engine
  settings.py         hardened JSON settings
  tray.py             pystray controller
  winutil.py          DPI, dark titlebar, single-instance, keep-awake
  log.py              rotating file log
  theme.py            palette
assets/icon.ico       app icon (generated)
scripts/make_icon.py  icon generator
scripts/smoke_test.py behavior checks
SleepTimer.spec       PyInstaller spec
file_version_info.txt exe version resource
build.bat             one-shot build
requirements.txt      runtime deps
LICENSE               MIT
```

## Windows edge cases (researched)

| # | Quirk | How this app handles it |
|---|-------|-------------------------|
| 1 | `rundll32 powrprof.dll,SetSuspendState 0,1,0` mis-parses args and hibernates when hibernate is enabled; fails silently on Modern Standby | Sleep/hibernate call `powrprof.SetSuspendState` via ctypes directly; `shutdown /h` first for hibernate with API fallback |
| 2 | `rundll32 user32.dll,LockWorkStation` uses the wrong calling convention and is flagged by EDR (seen in CONTI tooling) | Lock calls `user32.LockWorkStation()` via ctypes |
| 3 | `shutdown /a` "exit code 1116" is a myth — the 1116 is message text, exit codes vary | Abort parses output for `1116` / "no shutdown"; treated as idempotent success |
| 4 | `shutdown /s /t` without `/f` can be vetoed ("this app is preventing shutdown") | Default graceful; optional Force-close adds `/f`; failure text explains 1190/1314 privilege cases |
| 5 | `powercfg /a` is localized — hibernate parse breaks on non-English Windows | Registry `HibernateEnabled` checked first (locale-independent), powercfg second, default-True when unsure; re-verified at fire time |
| 6 | PC auto-sleeps during the wait, so the timer never fires until morning | `SetThreadExecutionState(ES_CONTINUOUS \| ES_SYSTEM_REQUIRED)` held while running (screen may still sleep — intentional); toggle in Preferences |
| 7 | Hibernate enabled ⇒ sleep shortcut hibernates instead | Real API with `Hibernate=FALSE`; preflight warns on Modern Standby (S0) PCs where S3 is gone |
| 8 | System-clock tweak / NTP / DST stretches or shrinks the wait | Countdown runs on `time.monotonic()`; schedule pins a wall deadline once at start; remaining uses `ceil` (never fires a second early) |
| 9 | Laptop lid / Modern Standby sleeps through the deadline | Next tick after resume collapses to fire instead of waiting a second full duration |
| 10 | Blurry Tk on 125–200% scaling | `SetProcessDpiAwareness(PER_MONITOR)` before `Tk()` |
| 11 | White title bar on a dark app | `DwmSetWindowAttribute(IMMERSIVE_DARK_MODE)` best-effort |
| 12 | Two copies schedule competing shutdowns | `CreateMutexW(Local\SleepTimer_Mutex_v1)`; second launch shows "already running" |
| 13 | Saved window position off-screen after monitor unplug | Geometry clamped to current screen on load |
| 14 | Settings corrupt / half-written on power loss | Per-field coercion, `.bak` backup, temp-file + atomic replace |
| 15 | Fast Startup makes `/s` a hybrid shutdown | Accepted as-is (still powers off); documented here instead of fought |
| 16 | No console in the exe ⇒ errors vanish | Rotating log file; OS-boundary exceptions are caught and shown, never crash the UI |
| 17 | Tray balloon spam / stale Cancel item | Tray title updates only on second change; Cancel enables only while a timer runs |
| 18 | Accidental 3-second shutdown | Durations < 5s (and schedule hits < 5s away) need a second confirmation |

## Known limits

- Hibernate needs hibernation enabled (`powercfg /hibernate on` as Administrator). The UI disables the option when Windows reports it unavailable.
- Tray needs `pystray` and `Pillow`. Without them the app still runs; close-to-tray falls back to minimize.
- Some PCs or group policies redirect Sleep to hibernate, or block sleep entirely (media apps, `powercfg /requests`). The app reports the refusal instead of pretending.
- Modern Standby (S0) PCs don't do classic S3 sleep — Sleep behaves like a light doze. Prefer Hibernate/Shutdown there.
- No cloud sync, accounts, ads, or telemetry.

## License

MIT. See [LICENSE](LICENSE).
