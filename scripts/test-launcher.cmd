@echo off
setlocal
set "MACCA_SOURCE=%~dp0.."
if not exist "%MACCA_SOURCE%\target\launcher-tests" mkdir "%MACCA_SOURCE%\target\launcher-tests"
"%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:exe /platform:x64 /optimize+ /main:LauncherTests /reference:System.Windows.Forms.dll /reference:System.Drawing.dll /reference:System.Core.dll /out:"%MACCA_SOURCE%\target\launcher-tests\LauncherTests.exe" "%MACCA_SOURCE%\launcher\Launcher.cs" "%MACCA_SOURCE%\launcher\LauncherTests.cs"
if errorlevel 1 exit /b %errorlevel%
"%MACCA_SOURCE%\target\launcher-tests\LauncherTests.exe" "%MACCA_SOURCE%\target\launcher-tests\launcher-preview.png"
exit /b %errorlevel%
