# The tester package of larp-dilih, in one command (from DILIH's scripts\package-testers.ps1). CNF's release
# layout, so larp's testers find their way: bin\larp.exe and its runtime, configure.cmd / series-x.cmd /
# series-s.cmd / options.ini (CNF's, package\), plus our larp-launcher.exe, README.txt (package\README.txt),
# BUILD.txt (commit, date, what is in it), SOURCE-OFFER.txt (GPL-3.0 section 6(b): no source in the package),
# LICENSE, CREDITS.md and licenses\ (package\licenses: the runtime's licence texts, SOURCES.txt says from where).
# It goes into a folder outside the repository and its .zip; nothing is uploaded.
#
# The build is a clean checkout of the commit to package in a folder outside the user profile (-BuildDir), so
# no path of this PC ends up in the programs; the script stops if one does. The package's own files (package\)
# come from this script's checkout, so any commit can be packaged.
#
#   $env:LARP_SHADERS_DIR = 'C:/path/to/larp-shaders'
#   powershell -ExecutionPolicy Bypass -File .\scripts\package-testers.ps1 -Branch larp-dilih [-Commit <rev>]
#
#   -Branch <name>  the branch to package (origin's when it has one, else the local one); named in BUILD.txt
#   -Commit <rev>   a commit of that branch instead of its tip
#   -Shaders include|exclude
#                   include (the owner's decision, 2026-12-05): the compiled replacement shaders built from
#                   LARP_SHADERS_DIR (larp's translations of the game's own shaders). exclude: an empty
#                   bin\shader-replace (larp stops at its start without the folder); the translator's output runs.
#   -Runtime <folder>
#                   laid out as CNF's bin\ (default %USERPROFILE%\larp-play\bin, read only): D3D12\ (Agility SDK,
#                   the version agility.rs names), dlss\, fsr\, streamline\ (NVIDIA Streamline SDK 2.14: sl.*.dll and
#                   nvngx_dlssg.dll, for the Skodar frame generator), fonts\ (the overlay's three fonts, as
#                   scripts\get-runtime.ps1 puts them there: checked against the same SHA-256)
#   -VcRedist <folder>
#                   the Visual C++ runtime (default: the newest x64 Microsoft.VC*.CRT of the installed Visual Studio)
#   -Contact <text> how to ask for the source, in SOURCE-OFFER.txt (default: in the channel or server the
#                   package came from; the owner's decision: no personal contact in the package)
#   -BuildDir       the checkout and its cargo target (default C:\build\larp-dilih); removed at the end
#   -KeepBuild      leave it
#   -Out <folder>   where the package goes (default %USERPROFILE%\larp-packages)
#
# Never in the package: ray-tracing position fetch's preview runtime (D3D12-sm610, shader-replace-610; it is
# off by default), game files, saves, caches, logs. The last step lists every file against an allowlist.
# Run it only when no game runs (heavy.sh): a release build takes several GB of RAM.
param(
    [string]$Branch = 'larp-dilih',
    [string]$Commit = '',
    [ValidateSet('include', 'exclude')][string]$Shaders = 'include',
    [string]$Runtime = (Join-Path $env:USERPROFILE 'larp-play\bin'),
    [string]$VcRedist = '',
    [string]$Contact = 'Request the complete corresponding source of this build in the channel or server where you obtained this package.',
    [string]$BuildDir = 'C:\build\larp-dilih',
    [switch]$KeepBuild,
    [string]$Out = (Join-Path $env:USERPROFILE 'larp-packages')
)
$ErrorActionPreference = 'Stop'
$here = Split-Path $PSScriptRoot -Parent
if (Get-Process larp, larp-cnf, dilih -ErrorAction SilentlyContinue) { throw 'larp.exe (or dilih.exe) runs: package when the game is closed' }
$Out = [IO.Path]::GetFullPath($Out)
$BuildDir = [IO.Path]::GetFullPath($BuildDir)
if ($Out.StartsWith($here, [StringComparison]::OrdinalIgnoreCase)) { throw "-Out must be outside the repository: $Out" }
if ($BuildDir.StartsWith($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase)) { throw "-BuildDir must be outside $env:USERPROFILE" }
if ($Shaders -eq 'include' -and -not $env:LARP_SHADERS_DIR) { throw '-Shaders include needs LARP_SHADERS_DIR (the shader sources the build compiles)' }

# The commit, and a clean checkout of it (a detached worktree of this repository).
& git -C $here fetch -q origin
$ref = $Branch
& git -C $here rev-parse -q --verify "refs/remotes/origin/$Branch" | Out-Null
if ($LASTEXITCODE -eq 0) { $ref = "origin/$Branch" }
$rev = if ($Commit) { $Commit } else { $ref }
$full = (& git -C $here rev-parse --verify "$rev^{commit}").Trim()
if ($LASTEXITCODE -ne 0) { throw "no commit $rev" }
& git -C $here merge-base --is-ancestor $full $ref
if ($LASTEXITCODE -ne 0) { throw "$rev is not on $ref" }
$commitShort = $full.Substring(0, 9)
$commitDate = (& git -C $here show -s --format=%ci $full).Trim()
$scriptCommit = (& git -C $here rev-parse --short=9 HEAD).Trim()
if (Test-Path $BuildDir) {
    # Only a worktree this script made is removed; anything else there stops it.
    if (-not (Test-Path (Join-Path $BuildDir '.git') -PathType Leaf)) { throw "$BuildDir exists and is not a worktree: move it away" }
    & git -C $here worktree remove --force $BuildDir
    if ($LASTEXITCODE -ne 0) { throw "could not remove the worktree $BuildDir" }
}
& git -C $here worktree add --detach $BuildDir $full
if ($LASTEXITCODE -ne 0) { throw "could not check out $full into $BuildDir" }

# The runtime's D3D12 DLLs must be the version larp.exe exports (D3D12SDKVersion): never the preview.
$sdk = [regex]::Match((Get-Content -Raw (Join-Path $BuildDir 'apps\larp\src\agility.rs')), 'D3D12SDKVersion: (?:u32 = |AtomicU32 = AtomicU32::new\()(\d+)').Groups[1].Value
foreach ($f in 'D3D12Core.dll', 'd3d12SDKLayers.dll') {
    $v = (Get-Item (Join-Path $Runtime "D3D12\$f")).VersionInfo.FileVersion
    if (-not $sdk -or -not $v.StartsWith("1.$sdk.")) { throw "$Runtime\D3D12\$f is $v, larp.exe asks for 1.$sdk" }
}
$coreVersion = (Get-Item (Join-Path $Runtime 'D3D12\D3D12Core.dll')).VersionInfo.FileVersion

# The Visual C++ runtime: Visual Studio's redistributable folder (its licence's Distributable List).
if (-not $VcRedist) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vs = & $vswhere -all -products * -property installationPath
    $VcRedist = Get-ChildItem -Directory ($vs | ForEach-Object { Join-Path $_ 'VC\Redist\MSVC\14.*\x64\Microsoft.VC*.CRT' }) |
        Sort-Object { [version]$_.Parent.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
    if (-not $VcRedist) { throw 'no Visual C++ redistributable in the installed Visual Studio: name one with -VcRedist' }
}

# The launcher and larp.exe, built in the checkout (the build also compiles the replacement shaders into
# <checkout>\target\shader-replace).
& (Join-Path $BuildDir 'scripts\build-launcher.ps1')
$launcher = Join-Path $BuildDir 'target\launcher\larp-launcher.exe'
# Source paths in the program's messages: the checkout's as '.', the cargo registry's as '~'.
$env:RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=~ --remap-path-prefix=$BuildDir=."
Push-Location $BuildDir
$ErrorActionPreference = 'Continue'   # (cargo writes its progress to the error stream)
try { & cargo build --release --locked -p larp --target-dir (Join-Path $BuildDir 'target'); $built = $LASTEXITCODE }
finally { Pop-Location; Remove-Item Env:RUSTFLAGS; $ErrorActionPreference = 'Stop' }
if ($built -ne 0) { throw 'larp did not build' }
$larp = Join-Path $BuildDir 'target\release\larp.exe'

# No path of this PC's user in either program, as 8-bit or UTF-16 text (the strings check).
$userPath = '[A-Za-z]:[\\/]+Users[\\/]+' + [regex]::Escape($env:USERNAME) + '\b'
foreach ($exe in $larp, $launcher) {
    $bytes = [IO.File]::ReadAllBytes($exe)
    $texts = @([Text.Encoding]::GetEncoding(28591).GetString($bytes), [Text.Encoding]::Unicode.GetString($bytes),
        [Text.Encoding]::Unicode.GetString($bytes, 1, $bytes.Length - 1))
    $hit = $texts | ForEach-Object { [regex]::Match($_, $userPath, 'IgnoreCase') } | Where-Object Success | Select-Object -First 1
    if ($hit) { throw "$exe holds a path of this PC's user ($($hit.Value)...)" }
}

$name = "larp-dilih-$commitShort"
$dir = Join-Path $Out $name
Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
$bin = Join-Path $dir 'bin'
New-Item -ItemType Directory $dir | Out-Null
Copy-Item (Join-Path $here 'package\*') $dir -Recurse
foreach ($d in 'D3D12', 'dlss', 'fsr', 'streamline', 'shader-replace', 'fonts') { New-Item -ItemType Directory -Force (Join-Path $bin $d) | Out-Null }
# The overlay's fonts (SIL OFL 1.1; licenses\fonts): the official files get-runtime.ps1 pins, by the same SHA-256.
$fontSha = [ordered]@{
    'ChakraPetch-SemiBold.ttf' = '45264DE3204DDBD5FB3E14A2402ACD5C630D16650AE5FC221D2C52DA46A6734B'
    'InterVariable.ttf'        = '29160A80FF49DDCAB2C97711247E08B1FAB27A484A329CE8B813D820DC559031'
    'JetBrainsMono-Bold.ttf'   = '5590990C82E097397517F275F430AF4546E1C45CFF408BDE4255DAD142479DCB'
}
foreach ($f in $fontSha.Keys) {
    $src = Join-Path $Runtime "fonts\$f"
    if (-not (Test-Path $src)) { throw "no $f in $Runtime\fonts (scripts\get-runtime.ps1 -Target $Runtime fetches it)" }
    if ((Get-FileHash $src -Algorithm SHA256).Hash -ne $fontSha[$f]) { throw "$src is not the official file (SHA-256 differs)" }
    Copy-Item $src (Join-Path $bin 'fonts')
}
Copy-Item $larp $bin
Copy-Item $launcher $dir
foreach ($f in 'LICENSE', 'CREDITS.md', 'CHANGELOG.md') { Copy-Item (Join-Path $BuildDir $f) $dir }
Copy-Item (Join-Path $Runtime 'D3D12\D3D12Core.dll'), (Join-Path $Runtime 'D3D12\d3d12SDKLayers.dll') (Join-Path $bin 'D3D12')
Copy-Item (Join-Path $Runtime 'dlss\nvngx_dlss*.dll') (Join-Path $bin 'dlss')
Copy-Item (Join-Path $Runtime 'fsr\amd_fidelityfx_*_dx12.dll') (Join-Path $bin 'fsr')
# NVIDIA Streamline (MIT; nvngx_dlssg under the DLSS licence) for the Skodar frame generator (owner 2026-12-06:
# "ship streamline with it"): the six files it loads, each signed by NVIDIA.
$slFiles = 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll', 'nvngx_dlssg.dll'
foreach ($f in $slFiles) {
    $src = Join-Path $Runtime "streamline\$f"
    if (-not (Test-Path $src)) { throw "no $f in $Runtime\streamline (NVIDIA Streamline SDK 2.14 bin\x64)" }
    $sig = Get-AuthenticodeSignature $src
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'NVIDIA Corporation') { throw "$src is not signed by NVIDIA" }
    Copy-Item $src (Join-Path $bin 'streamline')
}
foreach ($f in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') { Copy-Item (Join-Path $VcRedist $f) $bin }
# SDL3 (zlib): DualShock 4 / DualSense pads; without it larp sees XInput pads only.
if (-not (Test-Path (Join-Path $Runtime 'SDL3.dll'))) { throw "no SDL3.dll in $Runtime (the official SDL3 win32-x64 release)" }
Copy-Item (Join-Path $Runtime 'SDL3.dll') $bin

# Licences: the runtime's come with package\licenses; ours (compiled into larp.exe) from the checkout.
$lic = Join-Path $dir 'licenses'
foreach ($part in 'D3D12', 'dlss', 'fsr', 'vcruntime', 'sdl', 'streamline', 'fonts', 'fontdue') {
    if (-not (Get-ChildItem -File (Join-Path $lic $part) -ErrorAction SilentlyContinue)) { throw "no licence text in package\licenses\$part" }
}
New-Item -ItemType Directory -Force (Join-Path $lic 'd3d12ma'), (Join-Path $lic 'nis') | Out-Null
Copy-Item (Join-Path $BuildDir 'crates\larp-gpu\d3d12ma\LICENSE.txt'), (Join-Path $BuildDir 'crates\larp-gpu\d3d12ma\NOTICES.txt') (Join-Path $lic 'd3d12ma')
Copy-Item (Join-Path $BuildDir 'crates\larp-gpu\src\nis\LICENSE.txt') (Join-Path $lic 'nis')

# Replacement shaders: the outputs of today's sources only (the build never deletes an output whose source went).
$shaderCount = 0
if ($Shaders -eq 'include') {
    $replaceSrc = Join-Path $env:LARP_SHADERS_DIR 'replace'
    $compiled = Join-Path $BuildDir 'target\shader-replace'
    foreach ($src in Get-ChildItem -File (Join-Path $replaceSrc '*.hlsl')) {
        $base = [IO.Path]::GetFileNameWithoutExtension($src.Name)
        $dxil = Join-Path $compiled "$base.dxil"
        if (-not (Test-Path $dxil)) { throw "no ${dxil}: the build did not compile $($src.Name)" }
        Copy-Item $dxil (Join-Path $bin 'shader-replace')
        foreach ($ext in '.views', '.interface') {
            if (Test-Path (Join-Path $replaceSrc "$base$ext")) { Copy-Item (Join-Path $compiled "$base$ext") (Join-Path $bin 'shader-replace') }
        }
        $shaderCount++
    }
    if ($shaderCount -eq 0) { throw "no replacement shader sources in $replaceSrc" }
}

# options.ini: CNF's, as its release has it (an .ini cannot be in the repository: xtask policy).
@(
    '; What series-x.cmd and series-s.cmd start the game with: read at each launch.'
    ''
    '; Frames a second the game aims for: 30, 40, 60. The game''s own is 30. It wins over the'
    '; frame-rate cap of the menu in the game (F10).'
    'frame_rate = 60'
    ''
    '; The upscaler (DLSS or FSR), its mode and sharpening, frame generation and Reflex are set in the game, in the menu F10 shows: a'
    '; change there takes effect while the game runs and is kept in data\.'
    ''
    '; The game''s budget for streamed textures and geometry in MB: default, or a number lower than'
    '; the game''s own (6236 as a Series X, 3977 as a Series S), as 2000. For a card whose memory'
    '; fills (the VRAM row of the panel, F9). The game drops texture detail to fit; too low and'
    '; textures load and drop in turn. A number at or above the game''s own changes nothing.'
    'stream_budget = default'
) | Set-Content -Path (Join-Path $dir 'options.ini') -Encoding ASCII

$today = Get-Date
@(
    "Written offer for source code (GNU General Public License version 3, section 6(b))"
    ''
    "This package holds larp-dilih, built $($today.ToString('yyyy-MM-dd')) from commit $full ($Branch). It is"
    'larp by CNF (GPL-3.0) with changes by DropItLikeItsHot; CREDITS.md names every project it'
    'comes from. bin\larp.exe and larp-launcher.exe are licensed under the GNU General Public License, version 3'
    'or (at your option) any later version; the full text is in LICENSE.'
    ''
    'The source code is not included in this package. For at least three years from'
    "$($today.ToString('yyyy-MM-dd')) (until $($today.AddYears(3).ToString('yyyy-MM-dd'))), anyone who has this package can have the"
    'complete corresponding source code of this build, as section 1 of the licence defines it, at no more than'
    'the cost of physically supplying it, or for download at no charge.'
    ''
    "    $Contact"
    ''
    "Name the commit above ($commitShort)."
    ''
    'This program is free software: you can redistribute it and/or modify it under the terms of the GNU General'
    'Public License as published by the Free Software Foundation, either version 3 of the License, or (at your'
    'option) any later version. This program is distributed in the hope that it will be useful, but WITHOUT ANY'
    'WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the'
    'GNU General Public License for more details: LICENSE, or https://www.gnu.org/licenses/.'
    ''
    'The third-party files in bin\ (Microsoft, NVIDIA, AMD) are not covered by the GPL; their own licences are'
    'in licenses\.'
) | Set-Content -Path (Join-Path $dir 'SOURCE-OFFER.txt') -Encoding ASCII

function Get-Version([string]$file) { (Get-Item (Join-Path $bin $file)).VersionInfo.FileVersion }
@(
    "larp-dilih tester package $name"
    "Built $($today.ToString('yyyy-MM-dd HH:mm')) from branch $Branch, commit $full ($commitDate), in a clean checkout."
    "Packaged by scripts\package-testers.ps1 of commit $scriptCommit."
    "Replacement shaders: $(if ($Shaders -eq 'include') { "included ($shaderCount in bin\shader-replace)" } else { 'not included (bin\shader-replace is empty: the translator''s output runs for those programs)' })"
    'Ray-tracing position fetch: off, and its preview runtime is not in the package.'
    "Runtime: Agility SDK D3D12Core $coreVersion, DLSS $(Get-Version 'dlss\nvngx_dlss.dll'), FSR upscaler $(Get-Version 'fsr\amd_fidelityfx_upscaler_dx12.dll'), Visual C++ runtime $(Get-Version 'vcruntime140.dll')."
    'Licences: LICENSE (GPL-3.0-or-later), licenses\ (SOURCES.txt says where each comes from). Source: SOURCE-OFFER.txt.'
) | Set-Content -Path (Join-Path $dir 'BUILD.txt') -Encoding ASCII

# Every file against the allowlist: no game data, no preview runtime, no cache, save or log.
$allowed = @(
    '^(README\.txt|HOW-TO-PLAY\.txt|BUILD\.txt|SOURCE-OFFER\.txt|LICENSE|CREDITS\.md|CHANGELOG\.md|options\.ini|configure\.cmd|series-[sx]\.cmd|larp-launcher\.exe)$'
    '^bin\\(larp\.exe|launch\.ps1|configure\.ps1|msvcp140\.dll|vcruntime140(_1)?\.dll|SDL3\.dll)$'
    '^bin\\D3D12\\(D3D12Core|d3d12SDKLayers)\.dll$'
    '^bin\\dlss\\nvngx_dlss[dg]?\.dll$'
    '^bin\\streamline\\(sl\.(interposer|common|dlss_g|reflex|pcl)|nvngx_dlssg)\.dll$'
    '^bin\\fsr\\amd_fidelityfx_(loader|upscaler|framegeneration)_dx12\.dll$'
    '^bin\\fonts\\(ChakraPetch-SemiBold|InterVariable|JetBrainsMono-Bold)\.ttf$'
    '^bin\\shader-replace\\[0-9a-f]{16}\.(compute|pixel|vertex|mesh)\.(dxil|views|interface)$'
    '^licenses\\SOURCES\.txt$'
    '^licenses\\[^\\]+\\[^\\.]+(\.(txt|md|rtf|pdf|html?))?$'
)
$files = Get-ChildItem -Recurse -File $dir
$rel = $files | ForEach-Object { $_.FullName.Substring($dir.Length + 1) }
$bad = $rel | Where-Object { $r = $_; -not ($allowed | Where-Object { $r -cmatch $_ }) }
if ($bad) { throw "not for a tester package: $($bad -join ', ')" }
if ($Shaders -eq 'exclude' -and ($rel -like 'bin\shader-replace\*')) { throw 'replacement shaders in an -Shaders exclude package' }

$zip = "$dir.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
# Entry names with '/', as zip has them (.NET Framework writes '\' unless told).
[AppContext]::SetSwitch('Switch.System.IO.Compression.ZipFile.UseBackslash', $false)
Add-Type -AssemblyName System.IO.Compression.FileSystem
# CreateFromDirectory keeps the empty bin\shader-replace of an exclude package (larp stops without it).
[IO.Compression.ZipFile]::CreateFromDirectory($dir, $zip, [IO.Compression.CompressionLevel]::Optimal, $true)
if (-not $KeepBuild) { & git -C $here worktree remove --force $BuildDir }
$files | ForEach-Object { '{0,12:N0}  {1}' -f $_.Length, $_.FullName.Substring($dir.Length + 1) }
'{0,12:N0}  in {1} files; zip {2:N0} bytes' -f ($files | Measure-Object Length -Sum).Sum, $files.Count, (Get-Item $zip).Length
"package: $zip"
