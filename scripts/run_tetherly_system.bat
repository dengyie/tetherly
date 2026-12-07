@echo off
rem Tetherly SYSTEM launch chain (TetherlySystemLauncher scheduled task ->
rem launch_system.ps1 -> this bat). The daemon runs as LocalSystem so it can
rem inject into elevated (UAC) windows; it loads the SAME device identity as
rem the interactive-user chain from the default data dir:
rem   - identity.bin carries the 64 secret bytes (v0.2.20 dual-store; the
rem     interactive user's Credential Manager vault is invisible to SYSTEM by
rem     design, so the file side is SYSTEM's only store), and
rem   - store::grant_identity_file_system_read adds SYSTEM/Administrators
rem     read ACEs on the file, so this process can actually read it.
rem Do NOT point this at E:\code\tetherly\data: that directory holds an old,
rem retired identity and starting from it would present a different device id
rem to every paired peer (production 2026-11-12).
setlocal
set "REPO_DIR=%~dp0.."
if defined TETHERLY_DATA_DIR (
    set "DATA_DIR=%TETHERLY_DATA_DIR%"
) else if not "%~1"=="" (
    set "DATA_DIR=%~1"
) else (
    set "DATA_DIR=%LOCALAPPDATA%\tetherly"
)
if not exist "%DATA_DIR%" mkdir "%DATA_DIR%"
cd /d "%DATA_DIR%"
"%REPO_DIR%\target\release\tetherly.exe" --data-dir "%DATA_DIR%" run >> "%DATA_DIR%\tetherly_system.log" 2>&1
