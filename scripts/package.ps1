param([string]$Runtime, [switch]$UpdateBundled)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Runtime) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
    $Runtime = Join-Path $target 'release\macca-cl.exe'
}
if (-not (Test-Path -LiteralPath $Runtime)) { throw "Build macca-cl.exe first: $Runtime" }
$output = if ($UpdateBundled) { Join-Path $root 'bin\windows-x64' } else { Join-Path $root 'dist\MACCA CL' }
New-Item -ItemType Directory -Path $output -Force | Out-Null
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $compiler /nologo /target:winexe /platform:x64 /optimize+ "/win32manifest:$root\launcher\app.manifest" /reference:System.Windows.Forms.dll /reference:System.Drawing.dll /reference:System.Core.dll "/out:$output\MACCA CL.exe" "$root\launcher\Launcher.cs"
if ($LASTEXITCODE -ne 0) { throw 'Launcher compilation failed.' }
Copy-Item -LiteralPath $Runtime -Destination (Join-Path $output 'macca-cl.exe') -Force
Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination $output -Force
Copy-Item -LiteralPath (Join-Path $root 'NOTICE.md') -Destination $output -Force
Copy-Item -LiteralPath (Join-Path $root 'docs\WINDOWS-BUNDLE.md') -Destination (Join-Path $output 'README.md') -Force
$hashes = foreach ($name in @('MACCA CL.exe', 'macca-cl.exe')) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $hash = [BitConverter]::ToString($sha.ComputeHash([IO.File]::ReadAllBytes((Join-Path $output $name)))).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
    '{0}  {1}' -f $hash, $name
}
[IO.File]::WriteAllLines((Join-Path $output 'SHA256SUMS.txt'), [string[]]$hashes)
Write-Host "Prepared $output"
