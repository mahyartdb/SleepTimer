@echo off
setlocal
cd /d "%~dp0"

where python >nul 2>nul
if errorlevel 1 (
  echo ERROR: Python 3.10+ is required on the build machine.
  echo Install it from https://www.python.org/downloads/ and tick "Add python.exe to PATH".
  exit /b 1
)

echo Running behavior checks...
python scripts\smoke_test.py
if errorlevel 1 (
  echo ERROR: smoke tests failed. Fix before building.
  exit /b 1
)

echo Installing build dependencies...
python -m pip install -r requirements-build.txt
if errorlevel 1 exit /b 1

echo Generating icon...
python scripts\make_icon.py
if errorlevel 1 exit /b 1

echo Building SleepTimer.exe ...
python -m PyInstaller --noconfirm --clean SleepTimer.spec
if errorlevel 1 exit /b 1

echo.
echo Done. Output: dist\SleepTimer.exe
endlocal
