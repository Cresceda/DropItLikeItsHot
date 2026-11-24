@echo off
if defined VSCMD_VER exit /b 0
set "MACCA_VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if not exist "%MACCA_VSWHERE%" (
  echo Install Visual Studio Build Tools with Desktop development with C++.
  exit /b 1
)
for /f "usebackq tokens=*" %%I in (`"%MACCA_VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "MACCA_VS=%%I"
if not defined MACCA_VS exit /b 1
call "%MACCA_VS%\VC\Auxiliary\Build\vcvars64.bat" >nul
exit /b %errorlevel%
