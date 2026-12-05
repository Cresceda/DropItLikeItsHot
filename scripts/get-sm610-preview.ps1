# (dev only) Fetches the shader model 6.10 preview that DILIH_HW_RT_POSITION_FETCH=1 needs, from nuget.org, Microsoft's
# own packages only:
#   Microsoft.Direct3D.D3D12 1.722.0-preview   (Agility SDK: D3D12Core.dll, d3d12SDKLayers.dll)
#   Microsoft.Direct3D.DXC   1.10.2605.37-preview (dxc.exe, dxcompiler.dll, dxil.dll, dxv.exe: the tests' validator)
# into %LOCALAPPDATA%\dilih\sm610-preview\{agility,dxc} (outside the repository; nothing of it is committed, and
# .gitignore keeps *.dll / *.exe out besides). Each DLL and EXE kept must carry a valid Microsoft Authenticode signature.
# DILIH copies D3D12Core.dll and d3d12SDKLayers.dll from agility\build\native\bin\x64 (or DILIH_SM610_SDK) to
# <exe dir>\D3D12-sm610\ at its first run with the switch (crates/dilih-gpu/src/hwrt/posfetch.rs). Delete that
# folder after fetching a newer preview.
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\get-sm610-preview.ps1
param([string]$To = (Join-Path $env:LOCALAPPDATA 'dilih\sm610-preview'))
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$packages = @{ agility = 'Microsoft.Direct3D.D3D12/1.722.0-preview'; dxc = 'Microsoft.Direct3D.DXC/1.10.2605.37-preview' }
foreach ($name in $packages.Keys) {
    $dir = Join-Path $To $name
    $pkg = Join-Path $To "$name.zip"
    New-Item -ItemType Directory -Force $dir | Out-Null
    Invoke-WebRequest "https://www.nuget.org/api/v2/package/$($packages[$name])" -OutFile $pkg
    Expand-Archive -LiteralPath $pkg -DestinationPath $dir -Force
    Remove-Item -LiteralPath $pkg
    foreach ($f in Get-ChildItem -Recurse -File -LiteralPath $dir | Where-Object { $_.Extension -in '.dll', '.exe' }) {
        $sig = Get-AuthenticodeSignature -LiteralPath $f.FullName
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
            Remove-Item -LiteralPath $f.FullName
            Write-Warning "$($f.FullName): not validly signed by Microsoft ($($sig.Status)); deleted"
        }
    }
    Write-Host "$($packages[$name]) -> $dir"
}
Write-Host 'Run with DILIH_RT_NATIVE=1 DILIH_HW_RT_POSITION_FETCH=1 (Windows Developer Mode on). DILIH_SM610_SDK: another agility bin folder.'
