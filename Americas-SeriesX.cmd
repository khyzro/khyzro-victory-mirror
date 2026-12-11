@echo off
setlocal
set "VICTORY_CONSOLE=series-x"
if not defined VICTORY_GATHER_OPTIMIZE set "VICTORY_GATHER_OPTIMIZE=1"
if not defined VICTORY_SKIN_PACK set "VICTORY_SKIN_PACK=1"
if not defined VICTORY_CARD_LARGE_RESERVE set "VICTORY_CARD_LARGE_RESERVE=1"
if not defined VICTORY_HEAP_SYNC_COALESCE set "VICTORY_HEAP_SYNC_COALESCE=1"
if not defined VICTORY_PRIORITIZE_SLOW_REFRESHES set "VICTORY_PRIORITIZE_SLOW_REFRESHES=1"

rem Explicit legacy runners keep their existing settings and executable.
if defined VICTORY_RUNNER goto play
set "americas_runtime=%~dp0preparation\cool-fox-reference\target\player-runtime\victory.exe"
if exist "%~dp0scripts\play.ps1" goto portable
if exist "%americas_runtime%" goto runtime

rem Legacy path for the earlier build and its F9 material diagnostics.
if defined VICTORY_PRESENT_TIMES goto play
if "%AMERICAS_LIVE_MEASUREMENT%"=="0" goto play
set "americas_diag=%~dp0preparation\cool-fox-reference\target\player-live\victory.exe"
if not exist "%americas_diag%" goto measurement_unavailable
set "americas_stamp="
for /f "delims=" %%T in ('powershell.exe -NoLogo -NoProfile -Command "Get-Date -Format yyyyMMdd-HHmmss-fff"') do set "americas_stamp=%%T"
if not defined americas_stamp goto measurement_unavailable
set "americas_session=%~dp0preparation\benchmarks\player-live\sessions\%americas_stamp%"
mkdir "%americas_session%\material" 2>nul
if errorlevel 1 goto measurement_unavailable
set "VICTORY_RUNNER=%americas_diag%"
set "VICTORY_PRESENT_TIMES=%americas_session%\presents.csv"
set "VICTORY_F9_MATERIAL_DIR=%americas_session%\material"
set "VICTORY_F9_VEHICLE_SHADERS=%~dp0prototypes\leonida-native-boot\run\build\road-shader-names.tsv"
if not defined VICTORY_VEHICLE_COLOR_SAMPLES set "VICTORY_VEHICLE_COLOR_SAMPLES=1"
echo Americas FPS and F9 vehicle material measurement
echo "%americas_session%"
call "%~dp0CoolFox-RX6900XT.cmd" > "%americas_session%\player.log" 2>&1
exit /b %errorlevel%

:measurement_unavailable
echo Americas measurement could not start. Launching the regular build.
:play
call "%~dp0CoolFox-RX6900XT.cmd"
exit /b %errorlevel%

:portable
set "americas_runtime=%~dp0target\player-runtime\victory.exe"
if exist "%americas_runtime%" goto runtime
set "americas_runtime=%~dp0target\release\victory.exe"
if exist "%americas_runtime%" goto runtime
echo Build the release runner before starting the game.
exit /b 1

:runtime
powershell.exe -NoLogo -NoProfile -File "%~dp0Americas-Runtime.ps1" -Victory "%americas_runtime%"
exit /b %errorlevel%
