# Compiles the launcher with launcher\tests\*.cs into target\launcher\launcher-tests.exe and runs it, then
# asks the launcher itself what Play would start (--print-env; nothing is started, its own settings file is
# kept in a temporary folder).
#   .\scripts\test-launcher.ps1
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$out = Join-Path $repo 'target\launcher'
New-Item -ItemType Directory -Force $out | Out-Null
$exe = Join-Path $out 'launcher-tests.exe'
& $csc -nologo -platform:x64 "-out:$exe" -main:Larp.LauncherTests -r:System.dll -r:System.Drawing.dll -r:System.Windows.Forms.dll (Join-Path $repo 'launcher\*.cs') (Join-Path $repo 'launcher\tests\*.cs')
if ($LASTEXITCODE -ne 0) { throw 'the launcher tests did not compile' }
& $exe $repo
if ($LASTEXITCODE -ne 0) { throw 'launcher tests failed' }

& (Join-Path $PSScriptRoot 'build-launcher.ps1') | Out-Null
$env:LARP_LAUNCHER_DIR = Join-Path ([IO.Path]::GetTempPath()) ("larp-launcher-test-" + [Guid]::NewGuid().ToString('N'))
try {
    # A window program: its output is read through a pipe, which also waits for it.
    $said = (& (Join-Path $out 'larp-launcher.exe') --print-env | Out-String)
    foreach ($want in '--console series-x --execute -- -skipToIIS', 'LARP_RESOLUTION=2560x1440', 'LARP_NO_VIGNETTE=1', 'upscaler_mode = performance', 'window = borderless') {
        if (-not $said.Contains($want)) { throw "--print-env does not say '$want':`n$said" }
    }
    'launcher --print-env: as expected'
} finally {
    Remove-Item Env:LARP_LAUNCHER_DIR
}
