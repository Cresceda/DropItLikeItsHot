# The start script's contract with the test harness: `scripts\dilih.ps1 -PrintEnv` prints, for the same switches,
# byte for byte what the script of another commit prints (-Ref; the integration branch unless given) on this PC.
# Run it before merging any change to scripts\dilih.ps1 that is not meant to change what a run starts with:
#   powershell -ExecutionPolicy Bypass -File .\tests\printenv-contract.ps1 [-Ref <commit>]
# Exit code 0: identical for every set of switches below. 1: a difference (printed).
param([string]$Ref = 'origin/integrate/all-on')
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$now = Join-Path $repo 'scripts\dilih.ps1'
$old = Join-Path ([IO.Path]::GetTempPath()) "dilih-printenv-ref-$PID.ps1"
# (cmd's redirect, so the file is git's bytes and not PowerShell's re-encoding of them)
cmd /c "git -C `"$repo`" show `"${Ref}:scripts/dilih.ps1`" > `"$old`""
if ($LASTEXITCODE -ne 0) { throw "no scripts/dilih.ps1 at $Ref" }
# Any file that exists stands in for the game: -PrintEnv only takes its folder's name.
$game = $PSCommandPath
$sets = @(
    @(),
    @('-Console', 'series-x'),
    @('-Console', 'series-s'),
    @('-Console', 'series-x', '-RayTracing', '-RayReconstruction', '-Borderless'),
    @('-Console', 'series-x', '-Dxr'),
    @('-Console', 'series-x', '-TitleOutput'),
    @('-Raycast'),
    @('-FrameGen', '-FrameGenFrames', '3'),
    @('-Diag', '-VramGovernor'),
    @('-LowRam', '-LowVram', 'tight'),
    @('-NoWhip', '-NoThin', '-Port', '-BackAll'),
    @('-Sharpen', '0.5', '-Aniso', '16', '-AnisoTiled', '-LodBias', '-0.5', '-AmbientOcclusion', '0.6'),
    @('-RayTracing', '-ReflectFilter', '0.5', '-EnginePreset', 'performance', '-Mimalloc'),
    @('-PretendGpu', 'pascal', '-RayTracing'),
    @('-ThreadsAuto', '-SubmitFrames', '2', '-SubmitSplit', '-WatchTitleAt', '-MipDrop', '1', '-AutoA', '30'),
    @('-ProbeRays', '-Tiled', '-Hooks', '-PoolMirror', '-MirrorCheck', '-ComputeFirst', '-ColourFirst')
)
$bad = 0
try {
    foreach ($set in $sets) {
        $out = foreach ($script in $old, $now) {
            # (The script's coloured notes come out of the child with its lines: they are compared too.)
            , @(& powershell -NoProfile -ExecutionPolicy Bypass -File $script -Game $game -PrintEnv @set)
        }
        $same = ($out[0] -join "`n") -ceq ($out[1] -join "`n")
        if ($same -and $out[0].Count -gt 50) { "ok    $($out[0].Count) lines  $($set -join ' ')" }
        else {
            $bad++
            "DIFF  $($set -join ' ')"
            Compare-Object $out[0] $out[1] | ForEach-Object { "  $($_.SideIndicator) $($_.InputObject)" }
        }
    }
} finally { Remove-Item -LiteralPath $old -ErrorAction SilentlyContinue }
if ($bad) { "$bad of $($sets.Count) differ from $Ref"; exit 1 }
"all $($sets.Count) identical to $Ref"
