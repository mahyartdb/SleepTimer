# Sleep Timer 3.0 for Windows

Set a countdown or a clock time, then walk away. Sleep Timer shuts down, restarts, sleeps, hibernates, or locks your Windows PC when time is up — even if the app was closed, the machine slept, or the clock changed.

**Version:** 3.0.0
**OS:** Windows 10 or 11
**Language:** pure Rust (no Python, no interpreter, one 4.5 MB exe)

## Install

**Windows** (one line, downloads + launches):

```powershell
irm https://github.com/mahyartdb/SleepTimer/releases/download/v3.1.0/SleepTimer.exe -OutFile "$env:LOCALAPPDATA\SleepTimer\SleepTimer.exe"; Start-Process "$env:LOCALAPPDATA\SleepTimer\SleepTimer.exe"
```

**From source on Windows:**

```bat
cargo install --path shell --locked
```

**Linux / macOS**: the GUI and power actions are Windows-only (`InitiateSystemShutdownExW`, `SetSuspendState`, tray via `Shell_NotifyIcon`). The `core` crate is pure Rust and builds anywhere:

```sh
cargo test -p sleep-timer-core
```

## Behavior checks

```bat
cargo test --workspace
```

36 core tests cover the state machine without touching Windows: suspend across deadlines, missed-timer policies, boot-loop guard, cross-boot journal guard, pause/resume in both clock domains, DST-safe journal reconcile, early/stale timer rejection, grace countdown, media-ended trigger. Platform unit tests cover pipe IPC, local-date conversion, persistence writes, timer wakeups, battery parsing, and session-end handling.

## Features

- **Countdown** (HH:MM:SS, max 99:59:59) with presets, **clock-time mode** (next occurrence of HH:MM, tomorrow if passed, DST gaps roll forward), and **when media ends** (Windows media-session timeline, 90s audio-idle fallback, 6h hard cap)
- **Actions:** shut down, restart, sleep, hibernate, lock screen
- **Pause / resume** (unbiased-uptime re-anchored) and **+5 min extend**
- **Warning beeps** in the last 60s at 60/30/10/5/4/3/2/1
- **In-app grace** (15s sleep/hibernate, 5s lock) with live Cancel; 60s **OS abort window** for shutdown/restart (`shutdown /a` equivalent)
- **Keyboard:** Enter starts, Esc cancels, Space pauses, Ctrl+Q quits
- **Global hotkeys:** `Ctrl+Alt+C` cancel, `Ctrl+Alt+P` pause — work from any app, any fullscreen game
- **CLI / second-instance handoff:**

  ```bat
  SleepTimer.exe show
  SleepTimer.exe pause
  SleepTimer.exe cancel
  SleepTimer.exe quit
  ```

  Any verb forwards to the running instance over a named pipe; a bare double-click with the app already running surfaces it instead of erroring.
- **Volume fade-out** (optional, 1/2/5/10 min): master volume ramps to 10% before the deadline; restores on cancel or extend
- **Battery guard** (optional): swaps sleep→hibernate below a battery threshold on AC loss
- System tray with live tooltip; window title mirrors the countdown
- Options: always-on-top, close-to-tray, start minimized, keep-awake while waiting, force-close, warning sounds, fade, battery guard

## Design: dumb UI, pure backend

Three crates:

| Crate | Job |
|---|---|
| `core` | Pure Rust. Plan types, command-in/event-out state machine, journal schema, missed-policy logic. Injected clock traits; zero Windows code. |
| `platform` | All Win32/COM: unbiased-uptime clock, deadline thread, power actions, suspend/session listener, pipe IPC, atomic persistence, audit log, audio fade. |
| `shell` | egui window + tray. Renders snapshots, sends commands, holds zero timer truth. |

### The timer never dies with the UI

The deadline lives in a dedicated platform thread that blocks on a condition variable until the deadline (rechecking the clock periodically for wall-clock steps), not in egui repaints. A GPU reset, modal loop, or frozen window cannot move it.

### Two clocks, two meanings

- **"At 23:30"** stores a UTC epoch instant. Timezone/DST shifts are display-only; the wall deadline survives suspension and resume.
- **"In 45 minutes"** stores an unbiased-uptime deadline. Suspend *pauses* the countdown — 45 minutes means 45 awake minutes, and the machine never fires into a sleeping user's face on lid-open.

### Persistence that assumes the worst

- `state.json` journal written at **every** state transition, temp file + fsync + rename with AV-scanner retries, `%LOCALAPPDATA%\SleepTimer3` (never OneDrive-redirected). A corrupt journal backs itself up and resets clean rather than crash-looping.
- **Consume-before-execute**: the journal is marked consumed *before* the OS call. Combined with Fast Startup + autostart, this is the guard against the infinite reboot loop.
- **Missed timers** are classified: armed-past-deadline leftovers become a "Run now / Dismiss" prompt (NotifyOnly default — firing a shutdown the instant the lid opens is a bug, not a feature). FireLate and Cancel policies opt-in per settings.
- `audit.jsonl` forensic log with epoch + tick64 per line: "why did my PC shut down at 3am" has an answer.

### Power actions, the hard way (on purpose)

Sleep/hibernate call `SetSuspendState` directly — never `rundll32 powrprof.dll,SetSuspendState`, which mis-parses arguments and hibernates when hibernation is enabled. Lock calls `LockWorkStation` — never `rundll32 user32.dll,LockWorkStation`, which trips EDR heuristics. Shutdown/restart use `InitiateSystemShutdownExW` with a planned-maintenance reason code and `SeShutdownPrivilege` enabled explicitly (as `SetSuspendState` also requires); shutdown/restart stay abortable for the full 60s window. Named-pipe IPC is opened INBOUND, rejects remote clients, and restricts its DACL to the current user SID and LocalSystem.

Sleep-refusal detection: if Windows accepts the sleep call but no suspend arrives within 5 seconds (a driver veto, an Away-Mode app), the timer stands down and says so instead of lying.

### Windows quirks handled

| Quirk | Handling |
|---|---|
| `GetTickCount64` includes suspend time | Never used as a deadline; unbiased time is the authority |
| Monotonic clock pauses during S3/S4 | Dual-clock design: At plans use wall epoch, After plans use unbiased uptime |
| Timer fires instantly after long hibernate (v1 bug) | Unbiased-uptime deadlines pause across suspend |
| Fast Startup + autostart re-fires missed shutdown forever | Consume-before-execute journal ordering |
| Saved action disappears (hibernate disabled) | Blocked at start with a clear alert; never silently switches action |
| `shutdown /a` exit codes unreliable across builds | `InitiateSystemShutdownExW` + `AbortSystemShutdownW` API calls, no text parsing |
| Spring-forward DST gap | Next-occurrence round-trips through the OS timezone database; non-existent hours roll forward |
| NTP clock step mid-timer | `WM_TIMECHANGE` re-checks wall deadlines against the missed policy |
| Tray icon lost to explorer restart | Handled by tray-icon crate (`TaskbarCreated`) |
| AV scanner locks state.json mid-write | Bounded retry-rename, in-memory degrade |
| PC auto-sleeps during the wait | `ES_SYSTEM_REQUIRED` held while waiting (screen may still turn off) |
| Modern Standby (S0) "sleep" is a light doze | Warned at start; hibernate/shutdown suggested |
| Driver/Away-Mode blocks the sleep call | 5s suspend watchdog: stand down + notify, retry semantics documented |
| Two copies schedule competing shutdowns | Same mutex name as v2; pipe handoff forwards the verb instead |
| Media app blocks sleep at fire time | Failure text explains and stands down cleanly |

## Project layout

```
core/     plan, reducer, journal, settings (+36 tests, no Windows)
platform/ clock, timer thread, power, power events, audio fade, media watch,
          ipc, persistence, audit, migration, single instance
shell/    egui app, theme, tray, dialogs
Old-Sleeptimer/   v1 (Python/Tkinter) + v2 (egui prototype), kept for reference
```

## Settings & data

| File | Purpose |
|---|---|
| `%LOCALAPPDATA%\SleepTimer3\settings.json` | preferences |
| `%LOCALAPPDATA%\SleepTimer3\state.json` | live journal (boot-loop guard) |
| `%LOCALAPPDATA%\SleepTimer3\audit.jsonl` | forensic log, 256 KB rotated |
| `%APPDATA%\SleepTimer\settings.json` | v2 legacy — migrated once, renamed `.migrated.bak` |

No cloud, no accounts, no telemetry, no admin required.

## Known limits

- Hibernate needs hibernation enabled (`powercfg /hibernate on` as Administrator); the option disables itself when Windows reports it unavailable.
- After-plan timing on Modern Standby (S0) counts S0ix as awake time; drift there matches what the user perceives.
- Force-close (`/f` semantics via `bForceAppsClosed`) means Windows will not wait for unsaved work. Off is safer and default.
- `SleepTimer.exe quit` on a timer that's mid-grace shows a confirmation in the GUI, by design.
- "When media ends" uses SMTC when available and falls back to render-endpoint peak silence; media apps that expose neither (or play through exclusive-mode audio with no meter) may only stop the timer at the 6h cap.
- Toast notifications and process-exit triggers are planned for P2.

## License

MIT. See [LICENSE](Old-Sleeptimer/LICENSE).
