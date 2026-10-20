@echo off
cd /d "%~dp0"
REM Prefer the packaged exe when present.
if exist "%~dp0dist\SleepTimer.exe" (
    start "" "%~dp0dist\SleepTimer.exe"
    exit /b 0
)
pythonw -m sleep_timer 2>nul
if errorlevel 1 python -m sleep_timer
if errorlevel 1 (
    echo Python 3.10+ is required. Install from https://www.python.org/downloads/
    echo Then run: pip install -r requirements.txt
    pause
)
