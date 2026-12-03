# The fast build of the layer, in one command: dilih.exe optimised as one unit (cargo profile `fast`: fat LTO, one
# codegen unit) for processors with AVX2 (x86-64-v3), and, with -Pgo, laid out by the counts of a run
# (profile-guided optimisation). The code does what a release build's does: no switch is turned on or off.
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-fast.ps1
#       cargo build --profile fast --locked -p dilih, RUSTFLAGS -Ctarget-cpu=x86-64-v3, into target\fastbuild; then
#       dilih.exe is copied to target\fast\dilih.exe (scripts\dilih.ps1 starts the newer of target\fast and
#       target\release; scripts\package-testers.ps1 -Exe target\fast\dilih.exe packages it)
#   -Cpu x86-64-v3 | native | x86-64 | <any name rustc takes>
#       what the processor must have. x86-64-v3 (the default): AVX2, BMI1/2, FMA, LZCNT, MOVBE. The title itself
#       needs AVX2 (`dilih run` refuses to start it without), and every processor with AVX2 has the rest: no PC
#       that runs the title is left out. On a processor without AVX2 this exe ends with an illegal instruction
#       where a release build says why. native: this PC's own processor (not for a package). x86-64: as a release
#       build, the one-unit optimisation alone.
#   -Profile fast | release
#       the cargo profile. release: sixteen units a crate and nothing across crates, as every build so far, with
#       -Cpu on top: what the processor's instructions give by themselves.
#   -Pgo instrument
#       builds the exe that counts, target\pgo\dilih.exe (RUSTFLAGS add -Cprofile-generate=<PgoDir> --cfg
#       dilih_pgo), and removes the counts of earlier runs from <PgoDir>. Run the bench with it once, like any
#       run: it writes its counts into <PgoDir> every 20 s while the title runs (apps\dilih\src\pgo.rs; a run
#       ended from outside leaves the last whole file). It is slower than a release build: its frame rate says
#       nothing.
#   -Pgo use
#       merges the counts in <PgoDir> (llvm-profdata of this toolchain: 'rustup component add llvm-tools', once)
#       and builds with them (-Cprofile-use=<PgoDir>\dilih.profdata) into target\fast\dilih.exe as above.
#   -PgoDir <folder>     where the counts are (default target\pgo\profiles)
#   -TargetDir <folder>  cargo's folder for the build (default target\fastbuild; target\pgo\build with -Pgo instrument)
#   -OutDir <folder>     where dilih.exe is copied, its symbols (dilih.pdb) beside it (default target\fast;
#                        target\release-<Cpu> with -Profile release; target\pgo with -Pgo instrument). The exe is
#                        dilih.exe in every folder: what waits for a game to end looks for that name.
#   -Mimalloc            the cargo feature `mimalloc` (--features mimalloc): mimalloc linked in, and chosen at the
#                        start with DILIH_ALLOC=mimalloc; without that switch the exe still runs on the Windows heap
#   -Package             no path of this PC in the program (as scripts\package-testers.ps1 builds)
#
# To tell the gains apart, a build and a bench each (against target\release\dilih.exe of the same commit):
#   -Profile release                      the processor's instructions alone  -> target\release-x86-64-v3\dilih.exe
#   -Cpu x86-64 -OutDir target\one-unit   one unit alone
#   (nothing)                             both                                -> target\fast\dilih.exe
#   -Pgo instrument, a bench with target\pgo\dilih.exe, -Pgo use -OutDir target\fast-pgo
#                                         both, laid out by that bench's counts
#   -Profile release -Cpu x86-64 -Mimalloc -OutDir target\mimalloc
#                                         a release build with mimalloc in it: one exe, a bench without and one
#                                         with DILIH_ALLOC=mimalloc
#
# The counts belong to the source they were taken from: functions changed since are built without them (the rest
# still with), so take them again before a package. Both -Pgo steps with the same -Cpu and -Profile.
#
# Do not run it while dilih.exe runs or another cargo build is going: a one-unit build takes several GB of RAM and
# some minutes (a release build 1 to 2).
param(
    [string]$Cpu = 'x86-64-v3',
    [ValidateSet('fast', 'release')][string]$Profile = 'fast',
    [ValidateSet('', 'instrument', 'use')][string]$Pgo = '',
    [string]$PgoDir = '',
    [string]$TargetDir = '',
    [string]$OutDir = '',
    [switch]$Mimalloc,
    [switch]$Package
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
if (Get-Process dilih -ErrorAction SilentlyContinue) { throw 'dilih.exe is running: build when the game is closed' }

# A folder given by the caller, whole, from wherever the script was started (it need not exist yet).
function Get-Whole([string]$path) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($path) }

# The host's target, named so that the flags below reach the layer only, not the build scripts (an instrumented
# build script would write counts of its own into the folder). rustc is asked from inside the repository, so that
# its pinned toolchain (rust-toolchain.toml) answers wherever the script was started: the counts of a run are read
# by that toolchain's llvm-profdata and no other's.
Push-Location $repo
try {
    $triple = ((& rustc -vV) | Where-Object { $_ -like 'host:*' }) -replace '^host:\s*', ''
    $sysroot = "$(& rustc --print sysroot)".Trim()
} finally { Pop-Location }
if (-not $triple) { throw 'rustc -vV did not name its host' }
$PgoDir = if ($PgoDir) { Get-Whole $PgoDir } else { Join-Path $repo 'target\pgo\profiles' }
$profdata = Join-Path $PgoDir 'dilih.profdata'

$flags = @()
if ($Cpu -and $Cpu -ne 'x86-64') { $flags += "-Ctarget-cpu=$Cpu" }
$features = @()
if ($Mimalloc) { $features += '--features'; $features += 'mimalloc' }
if ($Package) { $flags += "--remap-path-prefix=$($env:USERPROFILE)=~"; $flags += "--remap-path-prefix=$repo=." }

# The files apps\dilih\src\pgo.rs wrote: of each process the one written as it ended by itself, else the last one
# written while it ran; a file the tool cannot read (a write cut short) is left out.
function Get-Counts([string]$tool) {
    # (The tool says on its error stream why it cannot read a file: that is no error of this script's.)
    $ErrorActionPreference = 'Continue'
    $byProcess = @{}
    Get-ChildItem -LiteralPath $PgoDir -Filter 'dilih-run-*.profraw' -ErrorAction SilentlyContinue |
        Sort-Object { $_.Name -notlike '*-exit.profraw' } |
        ForEach-Object {
            if ($_.Name -match '^dilih-run-(\d+)(-exit)?\.profraw$' -and $_.Length -gt 0 -and -not $byProcess.ContainsKey($Matches[1])) {
                $process = $Matches[1]
                & $tool show $_.FullName *> $null
                if ($LASTEXITCODE -eq 0) { $byProcess[$process] = $_.FullName }
                else { Write-Host "left out (not a whole file): $($_.Name)" -ForegroundColor Yellow }
            }
        }
    return @($byProcess.Values)
}

# Where cargo builds, and where the exe goes unless -OutDir says.
$build = Join-Path $repo 'target\fastbuild'
$out = if ($Profile -eq 'fast') { Join-Path $repo 'target\fast' } else { Join-Path $repo ("target\release-" + ($Cpu -replace '[^A-Za-z0-9._-]', '-')) }
switch ($Pgo) {
    'instrument' {
        # The counts of earlier runs go (they were another build's); nothing else in the folder is touched.
        New-Item -ItemType Directory -Force -Path $PgoDir | Out-Null
        Get-ChildItem -LiteralPath $PgoDir -File |
            Where-Object { $_.Name -match '^dilih-run-\d+(-exit)?\.(profraw|writing)$' -or $_.Name -eq 'dilih.profdata' } |
            Remove-Item -Force
        $flags += "-Cprofile-generate=$PgoDir"
        $flags += '--cfg'
        $flags += 'dilih_pgo'
        $build = Join-Path $repo 'target\pgo\build'
        $out = Join-Path $repo 'target\pgo'
        # (The exe's own default for where it writes: apps\dilih\build.rs.)
        $env:DILIH_PGO_DIR = $PgoDir
    }
    'use' {
        $tool = Join-Path $sysroot "lib\rustlib\$triple\bin\llvm-profdata.exe"
        if (-not (Test-Path -LiteralPath $tool)) {
            throw "llvm-profdata is not part of this toolchain yet: run 'rustup component add llvm-tools' in $repo (once), then this again"
        }
        $counts = Get-Counts $tool
        if ($counts.Count -eq 0) {
            throw "no counts in $PgoDir (dilih-run-<pid>.profraw): build with -Pgo instrument and run the bench with target\pgo\dilih.exe first"
        }
        & $tool merge -o $profdata @counts
        if ($LASTEXITCODE -ne 0) { throw 'llvm-profdata merge failed' }
        Write-Host ("counts of {0} run(s) merged: {1} ({2:N1} MB)" -f $counts.Count, $profdata, ((Get-Item -LiteralPath $profdata).Length / 1MB))
        $flags += "-Cprofile-use=$profdata"
    }
}
if ($TargetDir) { $build = Get-Whole $TargetDir }
if ($OutDir) { $out = Get-Whole $OutDir }
$out = Join-Path $out 'dilih.exe'

Write-Host "cargo build --profile $Profile --locked -p dilih $features --target $triple --target-dir $build" -ForegroundColor Cyan
Write-Host "RUSTFLAGS: $($flags -join ' ')" -ForegroundColor Cyan
# (One flag per item, so that a folder with a space in its name stays one flag.)
$before = $env:CARGO_ENCODED_RUSTFLAGS
$beforePlain = $env:RUSTFLAGS
$separator = [string][char]0x1f
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join $separator
# (Without a flag of ours cargo would take the caller's RUSTFLAGS instead: not in a build named by its flags.)
$env:RUSTFLAGS = $null
$began = Get-Date
Push-Location $repo
$ErrorActionPreference = 'Continue'   # (cargo writes its progress to the error stream)
try { & cargo build --profile $Profile --locked -p dilih @features --target $triple --target-dir $build; $built = $LASTEXITCODE }
finally {
    Pop-Location
    $ErrorActionPreference = 'Stop'
    if ($null -eq $before) { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue } else { $env:CARGO_ENCODED_RUSTFLAGS = $before }
    if ($null -ne $beforePlain) { $env:RUSTFLAGS = $beforePlain }
    if ($Pgo -eq 'instrument') { Remove-Item Env:DILIH_PGO_DIR -ErrorAction SilentlyContinue }
}
if ($built -ne 0) { throw 'the layer did not build' }
$exe = Join-Path $build "$triple\$Profile\dilih.exe"
New-Item -ItemType Directory -Force -Path (Split-Path $out -Parent) | Out-Null
Copy-Item -LiteralPath $exe -Destination $out -Force
# Its symbols beside it (dilih.pdb): the builds share cargo's folder, where the next one's take their place, and
# what names the frames of a crash report or a profile looks beside the exe when the place it was built in has
# other symbols or none.
$symbols = [System.IO.Path]::ChangeExtension($exe, 'pdb')
if (Test-Path -LiteralPath $symbols) { Copy-Item -LiteralPath $symbols -Destination ([System.IO.Path]::ChangeExtension($out, 'pdb')) -Force }
Write-Host ("built in {0:N0} s: {1} ({2:N1} MB)" -f ((Get-Date) - $began).TotalSeconds, $out, ((Get-Item -LiteralPath $out).Length / 1MB)) -ForegroundColor Green
if ($Pgo -eq 'instrument') {
    Write-Host "Now run the bench once with $out (its counts go to $PgoDir), then: scripts\build-fast.ps1 -Pgo use" -ForegroundColor Green
}
