# Builds the launcher (launcher\*.cs: Launcher.cs and Checks.cs) into target\release\DILIH-Launcher.exe, beside
# dilih.exe, with the C# compiler of the.NET Framework that Windows 10 and 11 have; nothing to
# install.
#   .\scripts\build-launcher.ps1
#   .\scripts\build-launcher.ps1 -Package     also builds dilih.exe (release, without this PC's paths in it) and puts
#                                             it, the launcher, scripts\dilih.ps1 (the launcher's base switches),
#                                             a README.txt and the licence into target\dilih-windows-x64 and its .zip
# The launcher finds dilih.exe beside itself and scripts\dilih.ps1 beside it or up to two folders up, so
# target\release\DILIH-Launcher.exe works in place after `cargo build --release -p dilih`.
param([switch]$Package)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
if (-not (Test-Path $csc)) { throw "No $csc (the .NET Framework 4 compiler)." }
$out = Join-Path $repo 'target\release'
New-Item -ItemType Directory -Force $out | Out-Null
$exe = Join-Path $out 'DILIH-Launcher.exe'
& $csc -nologo -target:winexe -platform:x64 -optimize+ "-out:$exe" -r:System.dll -r:System.Drawing.dll -r:System.Windows.Forms.dll (Join-Path $repo 'launcher\*.cs')
if ($LASTEXITCODE -ne 0) { throw 'the launcher did not compile' }
"built $exe"
# The launcher's own check, without a window: its presets, its lists' defaults and the home page's words against the
# product's rules (a 1440p picture, DLSS Quality with Ray Reconstruction, frame generation off, textures left alone).
$report = Join-Path $out 'launcher-selftest.txt'
$check = Start-Process -FilePath $exe -ArgumentList '--selftest', "`"$report`"" -Wait -PassThru
if ($check.ExitCode -ne 0) { Get-Content $report -ErrorAction SilentlyContinue; throw 'the launcher failed its self-test' }
'launcher self-test: ok'
if ($Package) {
    # The layer, built here so that no path of this PC is left in the program (the compiler writes source paths
    # into it for its error messages): into a target folder of its own, so the usual one keeps its build.
    $env:RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=~ --remap-path-prefix=$repo=."
    Push-Location $repo
    # (cargo writes its progress to the error stream: that must not end this script)
    $ErrorActionPreference = 'Continue'
    try { & cargo build --release --locked -p dilih --target-dir (Join-Path $repo 'target\package'); $built = $LASTEXITCODE }
    finally { Pop-Location; Remove-Item Env:RUSTFLAGS; $ErrorActionPreference = 'Stop' }
    if ($built -ne 0) { throw 'the layer did not build' }
    $dilih = Join-Path $repo 'target\package\release\dilih.exe'
    $dir = Join-Path $repo 'target\dilih-windows-x64'
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force (Join-Path $dir 'scripts') | Out-Null
    Copy-Item $exe, $dilih $dir
    Copy-Item (Join-Path $repo 'scripts\dilih.ps1') (Join-Path $dir 'scripts')
    Copy-Item (Join-Path $repo 'launcher\README.txt') $dir
    Copy-Item (Join-Path $repo 'LICENSE') $dir
    $zip = "$dir.zip"
    Remove-Item $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $dir '*') -DestinationPath $zip
    Get-ChildItem $dir, $zip | ForEach-Object { '{0,12:N0}  {1}  {2}' -f $_.Length, (Get-FileHash $_.FullName -Algorithm SHA256).Hash, $_.Name }
}
