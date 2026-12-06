# The tester package of larp-dilih, in one command (from DILIH's scripts\package-testers.ps1). CNF's release
# layout, so larp's testers find their way: bin\larp.exe and its runtime, configure.cmd / series-x.cmd /
# series-s.cmd / options.ini (CNF's, package\), plus our larp-launcher.exe, README.txt (package\README.txt),
# BUILD.txt (commit, date, what is in it), LICENSE, CREDITS.md and licenses\. It goes into a folder outside the
# repository and its .zip; nothing is uploaded.
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\package-testers.ps1 -Shaders include -Licenses <folder>
#
#   -Shaders include|exclude
#                 required, the owner's call each time: the compiled replacement shaders (target\shader-replace)
#                 are made from larp's translations of the game's own shaders. include: the ones built from
#                 LARP_SHADERS_DIR (which must be set). exclude: an empty bin\shader-replace (larp stops at its
#                 start without the folder) and larp runs the translator's output for those programs.
#   -Runtime <folder>
#                 the runtime to copy, laid out as CNF's bin\ (default %USERPROFILE%\larp-play\bin): D3D12\
#                 (Agility SDK, the version agility.rs names), dlss\, fsr\, msvcp140.dll, vcruntime140*.dll. Read only.
#   -Licenses <folder>
#                 the licence texts of that runtime, one subfolder each: D3D12, dlss, fsr, vcruntime. Copied to
#                 licenses\. Without it the script stops, unless -WithoutLicenses (a dry run: BUILD.txt then says
#                 the package is not for handing out).
#   -Exe <path>   package an already built larp.exe instead of building one (no cargo run); the shaders are
#                 still taken from this checkout's target\shader-replace.
#   -Out <folder> where the package goes (default %USERPROFILE%\larp-packages)
#   -TargetDir    cargo's target folder for the build (default target\package)
#   -AllowDirty   package with uncommitted changes (BUILD.txt then says so)
#
# Never in the package: ray-tracing position fetch's preview runtime (D3D12-sm610, shader-replace-610; it is
# off by default), d3d12SDKLayers.dll (debug layer only), game files, saves, caches, logs. The last step lists
# every file against an allowlist and stops on anything else.
# Do not run it while larp.exe runs or another heavy build is going: a release build takes several GB of RAM.
param(
    [Parameter(Mandatory = $true)][ValidateSet('include', 'exclude')][string]$Shaders,
    [string]$Runtime = (Join-Path $env:USERPROFILE 'larp-play\bin'),
    [string]$Licenses = '',
    [switch]$WithoutLicenses,
    [string]$Exe = '',
    [string]$Out = (Join-Path $env:USERPROFILE 'larp-packages'),
    [string]$TargetDir = '',
    [switch]$AllowDirty
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
Push-Location $repo
try {
    $branch = (& git rev-parse --abbrev-ref HEAD).Trim()
    $commit = (& git rev-parse --short=9 HEAD).Trim()
    if (-not $commit) { throw 'not a git checkout' }
    $dirty = [bool](& git status --porcelain --untracked-files=no)
    if ($dirty -and -not $AllowDirty) {
        throw "uncommitted changes: commit them (or -AllowDirty) so the package is the commit it names ($commit)"
    }
} finally { Pop-Location }
if (Get-Process larp, larp-cnf, dilih -ErrorAction SilentlyContinue) { throw 'larp.exe (or dilih.exe) runs: package when the game is closed' }
$Out = [IO.Path]::GetFullPath($Out)
if ($Out.StartsWith($repo, [StringComparison]::OrdinalIgnoreCase)) { throw "-Out must be outside the repository: $Out" }
if (-not $Licenses -and -not $WithoutLicenses) { throw '-Licenses <folder> (D3D12, dlss, fsr, vcruntime), or -WithoutLicenses for a dry run' }
$replaceSrc = $null
if ($Shaders -eq 'include') {
    if (-not $env:LARP_SHADERS_DIR) { throw '-Shaders include needs LARP_SHADERS_DIR (the shader sources the build compiles)' }
    $replaceSrc = Join-Path $env:LARP_SHADERS_DIR 'replace'
}

# The runtime's D3D12Core.dll must be the version larp.exe exports (D3D12SDKVersion): never the preview.
$sdk = [regex]::Match((Get-Content -Raw (Join-Path $repo 'apps\larp\src\agility.rs')), 'D3D12SDKVersion: u32 = (\d+)').Groups[1].Value
$core = Join-Path $Runtime 'D3D12\D3D12Core.dll'
$coreVersion = (Get-Item $core).VersionInfo.FileVersion
if (-not $sdk -or -not $coreVersion.StartsWith("1.$sdk.")) { throw "$core is $coreVersion, larp.exe asks for 1.$sdk" }

# The launcher (target\launcher\larp-launcher.exe).
& (Join-Path $PSScriptRoot 'build-launcher.ps1')
$launcher = Join-Path $repo 'target\launcher\larp-launcher.exe'

# larp.exe (its build also compiles the replacement shaders into target\shader-replace).
if ($Exe) {
    $larp = (Resolve-Path -LiteralPath $Exe).Path
    Write-Host "Packaging $larp (not built here: make sure it is commit $commit)" -ForegroundColor Yellow
} else {
    if (-not $TargetDir) { $TargetDir = Join-Path $repo 'target\package' }
    # No path of this PC in the program's messages (the compiler writes source paths into it); larp-core's
    # repository root (env!("CARGO_MANIFEST_DIR"), policy.rs) still holds the build folder: warned below.
    $env:RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=~ --remap-path-prefix=$repo=."
    Push-Location $repo
    $ErrorActionPreference = 'Continue'   # (cargo writes its progress to the error stream)
    try { & cargo build --release --locked -p larp --target-dir $TargetDir; $built = $LASTEXITCODE }
    finally { Pop-Location; Remove-Item Env:RUSTFLAGS; $ErrorActionPreference = 'Stop' }
    if ($built -ne 0) { throw 'larp did not build' }
    $larp = Join-Path $TargetDir 'release\larp.exe'
}

if ([IO.File]::ReadAllText($larp, [Text.Encoding]::GetEncoding(28591)).Contains($env:USERPROFILE)) {
    Write-Warning "larp.exe holds $env:USERPROFILE (larp-core's CARGO_MANIFEST_DIR): build from a folder outside it to keep it out"
}

$name = "larp-dilih-$commit"
$dir = Join-Path $Out $name
Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
$bin = Join-Path $dir 'bin'
New-Item -ItemType Directory $dir | Out-Null
Copy-Item (Join-Path $repo 'package\*') $dir -Recurse
foreach ($d in 'D3D12', 'dlss', 'fsr', 'shader-replace') { New-Item -ItemType Directory -Force (Join-Path $bin $d) | Out-Null }
Copy-Item $larp $bin
Copy-Item $launcher $dir
foreach ($f in 'LICENSE', 'CREDITS.md') { Copy-Item (Join-Path $repo $f) $dir }
Copy-Item $core (Join-Path $bin 'D3D12')
Copy-Item (Join-Path $Runtime 'dlss\nvngx_dlss*.dll') (Join-Path $bin 'dlss')
Copy-Item (Join-Path $Runtime 'fsr\amd_fidelityfx_*_dx12.dll') (Join-Path $bin 'fsr')
foreach ($f in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') { Copy-Item (Join-Path $Runtime $f) $bin }

# Licences: ours (in larp.exe) always; the runtime's from -Licenses.
$lic = Join-Path $dir 'licenses'
New-Item -ItemType Directory -Force (Join-Path $lic 'd3d12ma'), (Join-Path $lic 'nis') | Out-Null
Copy-Item (Join-Path $repo 'crates\larp-gpu\d3d12ma\LICENSE.txt'), (Join-Path $repo 'crates\larp-gpu\d3d12ma\NOTICES.txt') (Join-Path $lic 'd3d12ma')
Copy-Item (Join-Path $repo 'crates\larp-gpu\src\nis\LICENSE.txt') (Join-Path $lic 'nis')
if ($Licenses) {
    foreach ($part in 'D3D12', 'dlss', 'fsr', 'vcruntime') {
        $from = Get-ChildItem -File (Join-Path $Licenses $part) -ErrorAction SilentlyContinue
        if (-not $from) { throw "no licence text in $(Join-Path $Licenses $part)" }
        New-Item -ItemType Directory -Force (Join-Path $lic $part) | Out-Null
        $from | Copy-Item -Destination (Join-Path $lic $part)
    }
}

# Replacement shaders: the outputs of today's sources only (the build never deletes an output whose source went).
$shaderCount = 0
if ($Shaders -eq 'include') {
    $compiled = Join-Path $repo 'target\shader-replace'
    foreach ($src in Get-ChildItem -File (Join-Path $replaceSrc '*.hlsl')) {
        $base = [IO.Path]::GetFileNameWithoutExtension($src.Name)
        $dxil = Join-Path $compiled "$base.dxil"
        if (-not (Test-Path $dxil)) { throw "no ${dxil}: build larp with LARP_SHADERS_DIR=$env:LARP_SHADERS_DIR" }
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

function Get-Version([string]$file) { (Get-Item (Join-Path $bin $file)).VersionInfo.FileVersion }
@(
    "larp-dilih tester package $name"
    "Built $(Get-Date -Format 'yyyy-MM-dd HH:mm') from branch $branch, commit $commit$(if ($dirty) { ' with uncommitted changes' })."
    "larp.exe: $(if ($Exe) { 'given, not built by the packaging' } else { 'cargo build --release --locked -p larp' })"
    "Replacement shaders: $(if ($Shaders -eq 'include') { "included ($shaderCount in bin\shader-replace)" } else { 'not included (bin\shader-replace is empty: the translator''s output runs for those programs)' })"
    'Ray-tracing position fetch: off, and its preview runtime is not in the package.'
    "Runtime: Agility SDK D3D12Core $coreVersion, DLSS $(Get-Version 'dlss\nvngx_dlss.dll'), FSR upscaler $(Get-Version 'fsr\amd_fidelityfx_upscaler_dx12.dll'), Visual C++ runtime $(Get-Version 'vcruntime140.dll')."
    $(if ($Licenses) { 'Licences: licenses\.' } else { 'NOT FOR HANDING OUT: the runtime''s licence texts are missing (packaged with -WithoutLicenses).' })
) | Set-Content -Path (Join-Path $dir 'BUILD.txt') -Encoding ASCII

# Every file against the allowlist: no game data, no preview runtime, no cache, save or log.
$allowed = @(
    '^(README\.txt|BUILD\.txt|LICENSE|CREDITS\.md|options\.ini|configure\.cmd|series-[sx]\.cmd|larp-launcher\.exe)$'
    '^bin\\(larp\.exe|launch\.ps1|configure\.ps1|msvcp140\.dll|vcruntime140(_1)?\.dll)$'
    '^bin\\D3D12\\D3D12Core\.dll$'
    '^bin\\dlss\\nvngx_dlss[dg]?\.dll$'
    '^bin\\fsr\\amd_fidelityfx_(loader|upscaler|framegeneration)_dx12\.dll$'
    '^bin\\shader-replace\\[0-9a-f]{16}\.(compute|pixel|vertex|mesh)\.(dxil|views|interface)$'
    '^licenses\\[^\\]+\\[^\\.]+(\.(txt|md|rtf|pdf|html?))?$'
)
$files = Get-ChildItem -Recurse -File $dir
$rel = $files | ForEach-Object { $_.FullName.Substring($dir.Length + 1) }
$bad = $rel | Where-Object { $r = $_; -not ($allowed | Where-Object { $r -cmatch $_ }) }
if ($bad) { throw "not for a tester package: $($bad -join ', ')" }
if ($Shaders -eq 'exclude' -and ($rel -like 'bin\shader-replace\*')) { throw 'replacement shaders in an -Shaders exclude package' }

$zip = "$dir.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
# Entry names with '/', as zip has them (.NET Framework writes '' unless told).
[AppContext]::SetSwitch('Switch.System.IO.Compression.ZipFile.UseBackslash', $false)
Add-Type -AssemblyName System.IO.Compression.FileSystem
# CreateFromDirectory keeps the empty bin\shader-replace of an exclude package (larp stops without it).
[IO.Compression.ZipFile]::CreateFromDirectory($dir, $zip, [IO.Compression.CompressionLevel]::Optimal, $true)
$files | ForEach-Object { '{0,12:N0}  {1}' -f $_.Length, $_.FullName.Substring($dir.Length + 1) }
'{0,12:N0}  in {1} files; zip {2:N0} bytes' -f ($files | Measure-Object Length -Sum).Sum, $files.Count, (Get-Item $zip).Length
"package: $zip"
