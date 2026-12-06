# Compiles the launcher with launcher\tests\*.cs into target\launcher\launcher-tests.exe and runs it.
#   .\scripts\test-launcher.ps1
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$out = Join-Path $repo 'target\launcher'
New-Item -ItemType Directory -Force $out | Out-Null
$exe = Join-Path $out 'launcher-tests.exe'
& $csc -nologo -platform:x64 "-out:$exe" -main:Larp.RecommendedTests -r:System.dll -r:System.Drawing.dll -r:System.Windows.Forms.dll (Join-Path $repo 'launcher\*.cs') (Join-Path $repo 'launcher\tests\*.cs')
if ($LASTEXITCODE -ne 0) { throw 'the launcher tests did not compile' }
& $exe
if ($LASTEXITCODE -ne 0) { throw 'launcher tests failed' }
