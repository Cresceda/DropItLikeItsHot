@echo off
setlocal
set "MACCA_SOURCE=%~dp0"
call "%MACCA_SOURCE%scripts\setup-msvc.cmd"
if errorlevel 1 exit /b %errorlevel%
cd /d "%MACCA_SOURCE%"
cargo test --locked --workspace --features victory/diagnostics -- --test-threads=4 --nocapture
if errorlevel 1 exit /b %errorlevel%
call "%MACCA_SOURCE%scripts\test-launcher.cmd"
exit /b %errorlevel%
