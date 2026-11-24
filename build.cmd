@echo off
setlocal
set "MACCA_SOURCE=%~dp0"
call "%MACCA_SOURCE%scripts\setup-msvc.cmd"
if errorlevel 1 exit /b %errorlevel%
cd /d "%MACCA_SOURCE%"
cargo build --locked --release -p victory --bin macca-cl --features diagnostics
if errorlevel 1 exit /b %errorlevel%
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%MACCA_SOURCE%scripts\package.ps1"
exit /b %errorlevel%
