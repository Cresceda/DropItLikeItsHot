# The tester package, in one command (#70): dilih.exe (release, without this PC's paths in it), the launcher,
# scripts\dilih.ps1 (the launcher's base switches), README.txt / README.md / CREDITS.md / LICENSE / TESTERS.md,
# a BUILD.txt naming the branch and commit, and a package.ini the launcher applies once (RTX On = native ray
# tracing, full log, fullscreen borderless, no DILIH_LOW_VRAM left in Further switches so the layer's low-VRAM
# profile is auto). No resolution there: the launcher's own default (1440p; 1080p class on small cards) applies.
# No game files, no NVIDIA DLLs (Streamline / DLSS are fetched by each tester; NVIDIA's licence): the script
# refuses to zip a folder holding any.
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\package-testers.ps1
#       builds dilih.exe from the checked-out commit (cargo build --release --locked -p dilih into
#       target\package) and the launcher, then makes target\testers\DILIH-testers-<branch>-<commit>\ and its .zip
#   -Exe <path>       package an already built dilih.exe instead of building one (no cargo run)
#   -RayTracing on|off
#                     the launcher's Ray tracing for the package (default on: RTX On, native ray tracing)
#   -AllowDirty       package with uncommitted changes (BUILD.txt then says so)
#
# Do not run it while dilih.exe runs or another cargo build is going: a release build takes several GB of RAM.
param(
    [string]$Exe = '',
    [ValidateSet('on', 'off')][string]$RayTracing = 'on',
    [switch]$AllowDirty
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
Push-Location $repo
try {
    $branch = (& git rev-parse --abbrev-ref HEAD).Trim()
    $commit = (& git rev-parse --short=8 HEAD).Trim()
    if (-not $commit) { throw 'not a git checkout' }
    $dirty = [bool](& git status --porcelain --untracked-files=no)
    if ($dirty -and -not $AllowDirty) {
        throw "uncommitted changes: commit them (or -AllowDirty) so the package is the commit it names ($commit)"
    }
} finally { Pop-Location }
if (Get-Process dilih -ErrorAction SilentlyContinue) { throw 'dilih.exe is running: package when the game is closed' }

# The launcher (beside dilih.exe in target\release; the C# compiler of the .NET Framework).
& (Join-Path $PSScriptRoot 'build-launcher.ps1')
$launcher = Join-Path $repo 'target\release\DILIH-Launcher.exe'

# The layer.
if ($Exe) {
    $dilih = (Resolve-Path -LiteralPath $Exe).Path
    Write-Host "Packaging $dilih (not built here: make sure it is commit $commit)" -ForegroundColor Yellow
} else {
    # As build-launcher.ps1 -Package: no path of this PC in the program (the compiler writes source paths into
    # it for its messages), into a target folder of its own so the usual one keeps its build.
    $env:RUSTFLAGS = "--remap-path-prefix=$($env:USERPROFILE)=~ --remap-path-prefix=$repo=."
    Push-Location $repo
    $ErrorActionPreference = 'Continue'   # (cargo writes its progress to the error stream)
    try { & cargo build --release --locked -p dilih --target-dir (Join-Path $repo 'target\package'); $built = $LASTEXITCODE }
    finally { Pop-Location; Remove-Item Env:RUSTFLAGS; $ErrorActionPreference = 'Stop' }
    if ($built -ne 0) { throw 'the layer did not build' }
    $dilih = Join-Path $repo 'target\package\release\dilih.exe'
}

$name = "DILIH-testers-$($branch -replace '[^A-Za-z0-9._-]', '-')-$commit"
$out = Join-Path $repo 'target\testers'
$dir = Join-Path $out $name
Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $dir 'scripts') | Out-Null
Copy-Item $dilih (Join-Path $dir 'dilih.exe')
Copy-Item $launcher $dir
Copy-Item (Join-Path $repo 'scripts\dilih.ps1') (Join-Path $dir 'scripts')
Copy-Item (Join-Path $repo 'launcher\README.txt') $dir
foreach ($f in 'README.md', 'CREDITS.md', 'LICENSE', 'TESTERS.md') { Copy-Item (Join-Path $repo $f) $dir }

$stamp = Get-Date -Format 'yyyy-MM-dd HH:mm'
$id = "$branch-$commit-$(Get-Date -Format 'yyyyMMddHHmm')"
# Read by DILIH-Launcher.exe at its start, once per package_id (launcher\Launcher.cs, PackageDefaults).
@(
    '# Settings this package puts into %LOCALAPPDATA%\dilih\launcher.ini once, at the launcher''s first start.'
    '# They can be changed in the launcher afterwards; a newer package applies its own again.'
    "package_id=$id"
    "raytracing=$RayTracing"
    'log=full'
    'screen=borderless'
    'extra_drop=DILIH_LOW_VRAM'
) | Set-Content -Path (Join-Path $dir 'package.ini') -Encoding ASCII
$rtText = @{ on = 'RTX On (native ray tracing, DILIH_RT_NATIVE=1)'; off = 'RTX Off' }[$RayTracing]
@(
    "DILIH tester package $name"
    "Built $stamp from branch $branch, commit $commit$(if ($dirty) { ' with uncommitted changes' })."
    "dilih.exe: $(if ($Exe) { "given ($Exe)" } else { 'cargo build --release --locked -p dilih' })"
    "Launcher defaults (package.ini, applied once): Ray tracing $rtText, Log full, Window fullscreen borderless, low-VRAM profile auto. Resolution: the launcher's default, 1440p."
    'No game files and no NVIDIA files are included. See TESTERS.md.'
) | Set-Content -Path (Join-Path $dir 'BUILD.txt') -Encoding ASCII

# Only what is listed above: no DLL (NVIDIA's Streamline / DLSS / NGX, AMD's FidelityFX), no game data.
$allowed = 'dilih.exe', 'DILIH-Launcher.exe', 'dilih.ps1', 'README.txt', 'README.md', 'CREDITS.md', 'LICENSE',
    'TESTERS.md', 'package.ini', 'BUILD.txt'
$files = Get-ChildItem -Recurse -File $dir
$bad = $files | Where-Object { $_.Name -notin $allowed -or $_.Extension -in '.dll', '.rpf', '.xex', '.pdb' }
if ($bad) { throw "not for a tester package: $(($bad | ForEach-Object Name) -join ', ')" }

$zip = "$dir.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
Compress-Archive -Path $dir -DestinationPath $zip
$files + (Get-Item $zip) | ForEach-Object {
    '{0,12:N0}  {1}  {2}' -f $_.Length, (Get-FileHash $_.FullName -Algorithm SHA256).Hash.Substring(0, 16), $_.FullName.Substring($out.Length + 1)
}
"package: $zip"
