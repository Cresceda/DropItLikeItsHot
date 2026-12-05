# Clears HIGH_ENTROPY_VA in a dilih.exe, for DILIH_GARLIC_CARD=1 runs (crates/dilih-gpu/src/garlic.rs).
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\garlic-exe.ps1 -Exe <garlic build>\dilih.exe
#       clears bit 0x20 of DllCharacteristics (IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA) in that file, in place:
#       what linking with /HIGHENTROPYVA:NO gives. Point it at the A/B arm's own build; the name stays dilih.exe so
#       that the harness and the build lock still see the game's process.
#
# Why not the link flag for every build: without HIGH_ENTROPY_VA every bottom-up allocation of the process (the
# heap, the driver's, NGX's, thread stacks) starts at 16 MB at most instead of 1 to 3 TiB, so it lands among the
# title's 32-bit and 40-bit memory. The garlic steering needs that (a window then holds the address space some
# 15 ms, not seconds); a plain run should not take the risk. ASLR of the images (DYNAMIC_BASE) is unchanged.
param([Parameter(Mandatory = $true)][string]$Exe)
$ErrorActionPreference = "Stop"
$path = (Resolve-Path $Exe).Path
$bytes = [IO.File]::ReadAllBytes($path)
$nt = [BitConverter]::ToInt32($bytes, 0x3c)
if ([BitConverter]::ToUInt32($bytes, $nt) -ne 0x4550 -or [BitConverter]::ToUInt16($bytes, $nt + 24) -ne 0x20b) {
    throw "$Exe is not a 64-bit PE image"
}
$at = $nt + 24 + 70
$before = [BitConverter]::ToUInt16($bytes, $at)
$bytes[$at] = $bytes[$at] -band 0xDF
[IO.File]::WriteAllBytes($path, $bytes)
"{0}: DllCharacteristics {1:x4} -> {2:x4} (HIGH_ENTROPY_VA off)" -f $path, $before, [BitConverter]::ToUInt16($bytes, $at)
