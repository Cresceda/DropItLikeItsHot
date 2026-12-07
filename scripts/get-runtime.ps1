# Downloads the runtime larp.exe loads beside itself and puts it in target\release, so a checkout's build
# runs from there.
#
#   D3D12\D3D12Core.dll, D3D12\d3d12SDKLayers.dll
#       Microsoft's Agility SDK (NuGet package Microsoft.Direct3D.D3D12), the version apps\larp\src\agility.rs
#       asks for. Without it larp falls back to Windows' own runtime, which on Windows 11 24H2 has no
#       ID3D12Device15: no buffer views by byte offset (larp_gpu byteviews).
#   SDL3.dll
#       SDL 3 (official win32-x64 release): DualShock 4 / DualSense pads. Without it, XInput pads only.
#   fsr\amd_fidelityfx_{loader,upscaler,framegeneration}_dx12.dll
#       AMD FidelityFX SDK 2.4.0 (Kits/FidelityFX/signedbin): FSR upscaling at any scale, FSR frame generation.
#       larp loads it from LARP_FSR_PATH.
#   dlss\nvngx_dlss{,d,g}.dll
#       NVIDIA DLSS SDK 310.9.16 (lib/Windows_x86_64/rel): DLSS, ray reconstruction, frame generation. NVIDIA
#       cards only. larp loads it from LARP_DLSS_PATH.
#   fonts\ChakraPetch-SemiBold.ttf, fonts\InterVariable.ttf, fonts\JetBrainsMono-Bold.ttf
#       The overlay's fonts (F10 menu, F9 panel; SIL OFL 1.1): Chakra Petch and Inter from Google Fonts'
#       repository, JetBrains Mono from its own (v2.304). Without them the overlay uses Windows' Segoe UI and
#       Consolas.
#
# The same sources as package\licenses\SOURCES.txt. Downloads are kept in -Cache and not fetched again.
# FSR's and DLSS's files are pinned by SHA-256 and must be signed by AMD / NVIDIA; the fonts are pinned by SHA-256.
#
# The replacement shaders are not part of it: they are compiled by the build, from LARP_SHADERS_DIR
# (README, Building). The script ends with a warning when target\shader-replace holds none.
#
# It always fetches all of them.
#
#   pwsh -File .\scripts\get-runtime.ps1
#
#   -Target <folder>      where larp.exe is (default <repo>\target\release)
#   -AgilityVersion       the NuGet version (default 1.620.2); must match agility.rs's D3D12SDKVersion
#   -SdlVersion           default 3.4.22
#   -Cache <folder>       downloads (default <LARP_CACHE_DIR>\downloads, else %LOCALAPPDATA%\larp\cache\downloads)
#   -Force                download and copy again even when the files are there
#   -NoFsr                skip AMD FSR (fsr\)
#   -Dlss                 also put NVIDIA DLSS in dlss\ (left out unless asked)
param(
    [string]$Target = '',
    [string]$AgilityVersion = '1.620.2',
    [string]$SdlVersion = '3.4.22',
    [string]$Cache = (Join-Path $(if ($env:LARP_CACHE_DIR) { $env:LARP_CACHE_DIR } else { Join-Path $env:LOCALAPPDATA 'larp\cache' }) 'downloads'),
    [switch]$Force,
    [switch]$NoFsr,
    [switch]$Dlss
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is many times slower with its progress bar
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem

$repo = Split-Path $PSScriptRoot -Parent
if (-not $Target) { $Target = Join-Path $repo 'target\release' }
if (Get-Process larp -ErrorAction SilentlyContinue) { throw 'larp.exe runs: close the game first (its DLLs are in use)' }
New-Item -ItemType Directory -Force $Cache | Out-Null

# Downloads $Url into the cache once; returns the file.
function Get-Download([string]$Url, [string]$Name) {
    $file = Join-Path $Cache $Name
    if ($Force -or -not (Test-Path $file)) {
        Write-Host "download  $Url"
        $part = "$file.part"
        Invoke-WebRequest -Uri $Url -OutFile $part -UseBasicParsing
        Move-Item -Force $part $file
    } else {
        Write-Host "cached    $file"
    }
    $file
}

# Writes the archive's entry $Entry to $Dest (only that entry: nothing else of the archive is unpacked).
function Expand-Entry([string]$Zip, [string]$Entry, [string]$Dest) {
    $archive = [IO.Compression.ZipFile]::OpenRead($Zip)
    try {
        $e = $archive.Entries | Where-Object { $_.FullName -eq $Entry } | Select-Object -First 1
        if (-not $e) { throw "$Zip has no $Entry" }
        New-Item -ItemType Directory -Force (Split-Path $Dest -Parent) | Out-Null
        [IO.Compression.ZipFileExtensions]::ExtractToFile($e, $Dest, $true)
    } finally { $archive.Dispose() }
}

New-Item -ItemType Directory -Force $Target | Out-Null

# --- Agility SDK ------------------------------------------------------------
$agility = Get-Content -Raw (Join-Path $repo 'apps\larp\src\agility.rs')
$sdk = [regex]::Match($agility, 'D3D12SDKVersion: (?:u32 = |AtomicU32 = AtomicU32::new\()(\d+)').Groups[1].Value
if (-not $sdk) { throw 'no D3D12SDKVersion in apps\larp\src\agility.rs' }
if (-not $AgilityVersion.StartsWith("1.$sdk.")) { throw "-AgilityVersion $AgilityVersion is not the version larp.exe asks for (1.$sdk.x)" }

$d3d12 = Join-Path $Target 'D3D12'
$core = Join-Path $d3d12 'D3D12Core.dll'
$have = if (Test-Path $core) { (Get-Item $core).VersionInfo.FileVersion } else { '' }
if ($Force -or -not $have.StartsWith("1.$sdk.")) {
    $pkg = Get-Download "https://www.nuget.org/api/v2/package/Microsoft.Direct3D.D3D12/$AgilityVersion" "Microsoft.Direct3D.D3D12.$AgilityVersion.nupkg"
    foreach ($f in 'D3D12Core.dll', 'd3d12SDKLayers.dll') {
        Expand-Entry $pkg "build/native/bin/x64/$f" (Join-Path $d3d12 $f)
    }
} else {
    Write-Host "present   $core ($have)"
}
foreach ($f in 'D3D12Core.dll', 'd3d12SDKLayers.dll') {
    $p = Join-Path $d3d12 $f
    $v = (Get-Item $p).VersionInfo.FileVersion
    if (-not $v.StartsWith("1.$sdk.")) { throw "$p is $v, larp.exe asks for 1.$sdk" }
    $sig = Get-AuthenticodeSignature $p
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        throw "$p is not signed by Microsoft ($($sig.Status))"
    }
}
Write-Host "D3D12     $d3d12 (Agility SDK $((Get-Item $core).VersionInfo.FileVersion), signed by Microsoft)"

# --- SDL3 -------------------------------------------------------------------
$sdl = Join-Path $Target 'SDL3.dll'
# SDL's version resource reads "3, 4, 22, 0": compare the numbers, not the text.
function Get-DllVersion([string]$p) { $i = (Get-Item $p).VersionInfo; '{0}.{1}.{2}' -f $i.FileMajorPart, $i.FileMinorPart, $i.FileBuildPart }
$have = if (Test-Path $sdl) { Get-DllVersion $sdl } else { '' }
if ($Force -or $have -ne $SdlVersion) {
    $zip = Get-Download "https://github.com/libsdl-org/SDL/releases/download/release-$SdlVersion/SDL3-$SdlVersion-win32-x64.zip" "SDL3-$SdlVersion-win32-x64.zip"
    Expand-Entry $zip 'SDL3.dll' $sdl
} else {
    Write-Host "present   $sdl ($have)"
}
if ((Get-DllVersion $sdl) -ne $SdlVersion) { throw "$sdl is $(Get-DllVersion $sdl), not $SdlVersion" }
# SDL3.dll is not signed: the versions we know are pinned by SHA-256 (from SDL's own release zip).
$sdlSha = @{ '3.4.22' = '6CFFCF8ABEA2D0368AC7685E1E9BDF02A4F8D02BC33F623801F5898DE70C9AA1' }
if ($sdlSha.ContainsKey($SdlVersion)) {
    if ((Get-FileHash $sdl -Algorithm SHA256).Hash -ne $sdlSha[$SdlVersion]) { throw "$sdl is not SDL $SdlVersion's release file (SHA-256 differs)" }
} else { Write-Warning "SDL $SdlVersion has no pinned SHA-256 here: only its version was checked" }
Write-Host "SDL3      $sdl ($SdlVersion)"

# --- FSR and DLSS: single files of a tagged GitHub tree, pinned by hash -----------------------------------------
# Puts each of $Files (name = SHA-256) from $BaseUrl into $Dest, unless the file there already has that hash;
# every file must then have its hash and a valid signature whose subject matches $Signer.
function Install-Pinned([string]$Label, [string]$BaseUrl, [string]$CacheName, [hashtable]$Files, [string]$Dest, [string]$Signer) {
    New-Item -ItemType Directory -Force $Dest | Out-Null
    foreach ($f in $Files.Keys | Sort-Object) {
        $p = Join-Path $Dest $f
        if (-not $Force -and (Test-Path $p) -and (Get-FileHash $p -Algorithm SHA256).Hash -eq $Files[$f]) {
            Write-Host "present   $p"
            continue
        }
        $cached = Get-Download "$BaseUrl/$f" "$CacheName\$f"
        if ((Get-FileHash $cached -Algorithm SHA256).Hash -ne $Files[$f]) {
            Remove-Item $cached
            throw "$BaseUrl/$f is not the pinned file (SHA-256 differs): removed from the cache"
        }
        Copy-Item -Force $cached $p
    }
    foreach ($f in $Files.Keys) {
        $p = Join-Path $Dest $f
        if ((Get-FileHash $p -Algorithm SHA256).Hash -ne $Files[$f]) { throw "$p is not the pinned file" }
        $sig = Get-AuthenticodeSignature $p
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch $Signer) { throw "$p is not signed by $Signer ($($sig.Status))" }
    }
    Write-Host ("{0,-9} {1} (pinned, signed by {2})" -f $Label, $Dest, $Signer)
}
New-Item -ItemType Directory -Force (Join-Path $Cache 'fsr-2.4.0'), (Join-Path $Cache 'dlss-310.9.16') | Out-Null

$fsrDir = Join-Path $Target 'fsr'
if (-not $NoFsr) {
Install-Pinned 'FSR' 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin' 'fsr-2.4.0' @{
    'amd_fidelityfx_loader_dx12.dll'          = 'E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB'
    'amd_fidelityfx_upscaler_dx12.dll'        = 'AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE'
    'amd_fidelityfx_framegeneration_dx12.dll' = 'E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6'
} $fsrDir 'Advanced Micro Devices'
}
$dlssDir = Join-Path $Target 'dlss'
if ($Dlss) {
Install-Pinned 'DLSS' 'https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel' 'dlss-310.9.16' @{
    'nvngx_dlss.dll'  = 'D00B5B0AB29C3CA101B70C3A5ECB3A01B7EF33766A3383A28A18623083E6123E'
    'nvngx_dlssd.dll' = 'B49435AE346F227FEAFE7BBE937D88277EA0EE7323975EC06488F377FDB46CEE'
    'nvngx_dlssg.dll' = '8D59D49B36410DD6B62FEF2503A5871D347415BD85D943FA0848563A95DD50C7'
} $dlssDir 'NVIDIA Corporation'
}

# --- the overlay's fonts (SIL OFL 1.1; not signed: pinned by SHA-256) ------------------------------------------
$fontsDir = Join-Path $Target 'fonts'
New-Item -ItemType Directory -Force $fontsDir, (Join-Path $Cache 'fonts') | Out-Null
$fonts = [ordered]@{
    'ChakraPetch-SemiBold.ttf' = @('https://raw.githubusercontent.com/google/fonts/4febb7aee8aa924ee197e5d6e47365ea4bbb1426/ofl/chakrapetch/ChakraPetch-SemiBold.ttf', '45264DE3204DDBD5FB3E14A2402ACD5C630D16650AE5FC221D2C52DA46A6734B')
    'InterVariable.ttf'        = @('https://raw.githubusercontent.com/google/fonts/dbfdcd6cf817c18d0ea706577a40d9c490f2d821/ofl/inter/Inter%5Bopsz%2Cwght%5D.ttf', '29160A80FF49DDCAB2C97711247E08B1FAB27A484A329CE8B813D820DC559031')
    'JetBrainsMono-Bold.ttf'   = @('https://raw.githubusercontent.com/JetBrains/JetBrainsMono/v2.304/fonts/ttf/JetBrainsMono-Bold.ttf', '5590990C82E097397517F275F430AF4546E1C45CFF408BDE4255DAD142479DCB')
}
foreach ($f in $fonts.Keys) {
    $p = Join-Path $fontsDir $f
    $url, $sha = $fonts[$f]
    if ($Force -or -not (Test-Path $p) -or (Get-FileHash $p -Algorithm SHA256).Hash -ne $sha) {
        $cached = Get-Download $url "fonts\$f"
        if ((Get-FileHash $cached -Algorithm SHA256).Hash -ne $sha) { Remove-Item $cached; throw "$url is not the pinned file (SHA-256 differs): removed from the cache" }
        Copy-Item -Force $cached $p
    }
    if ((Get-FileHash $p -Algorithm SHA256).Hash -ne $sha) { throw "$p is not the pinned file" }
}
Write-Host "fonts     $fontsDir (pinned)"

# --- what larp.exe will find ------------------------------------------------
$exe = Join-Path $Target 'larp.exe'
if (-not (Test-Path $exe)) { Write-Warning "no $exe yet: build it (cargo build --release -p larp)" }
$replace = Join-Path (Split-Path $Target -Parent) 'shader-replace'
$count = @(Get-ChildItem $replace -Filter *.dxil -ErrorAction SilentlyContinue).Count
if ($count -eq 0) {
    Write-Warning "no compiled replacement shaders in ${replace}: set LARP_SHADERS_DIR to the folder holding their replace\ and build again (their sources are not in the repository)"
} else {
    Write-Host "shaders   $count compiled in $replace"
}
# larp reads FSR and DLSS only from the folders these name (D3D12\ and SDL3.dll it finds beside itself).
$envLines = @()
if (Test-Path (Join-Path $fsrDir 'amd_fidelityfx_loader_dx12.dll')) { $envLines += "`$env:LARP_FSR_PATH  = '$fsrDir'" }
if (Test-Path (Join-Path $dlssDir 'nvngx_dlss.dll')) { $envLines += "`$env:LARP_DLSS_PATH = '$dlssDir'" }
if ($envLines) {
    Write-Host ''
    Write-Host 'Set before running larp.exe:'
    $envLines | ForEach-Object { Write-Host "  $_" }
}
