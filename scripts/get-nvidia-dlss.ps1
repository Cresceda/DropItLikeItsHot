# Fetches NVIDIA's Streamline SDK release from NVIDIA's own GitHub and keeps only the files DILIH loads for DLSS,
# DLSS frame generation and ray reconstruction (DILIH_DLSS, DILIH_FRAMEGEN, DILIH_DLSS_RR), with NVIDIA's licence
# texts beside them, in one folder; then says how to point DILIH_STREAMLINE_DIR (or the launcher's Streamline
# folder) at it. Nothing of NVIDIA's is needed to build DILIH: the files are loaded when the game runs.
#
# NVIDIA's files are under NVIDIA's licences (read the license*.txt files it saves) and must never be committed or
# shipped with DILIH: the script refuses a folder inside this repository, and .gitignore keeps *.dll out besides.
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\get-nvidia-dlss.ps1
#       downloads streamline-sdk-<tag>.zip (about 260 MB) into a temporary folder, checks its SHA-256 against the
#       digest GitHub publishes for the release asset, takes the files below out of its bin\x64 into
#       %LOCALAPPDATA%\dilih\streamline\<tag>, checks each one's size against the archive and its Authenticode
#       signature (valid, signed by NVIDIA), writes SHA256SUMS.txt there and deletes the archive
#   -To <folder>      another folder for them (not inside this repository)
#   -Tag <tag>        another Streamline release (default v2.14.16, the one DILIH is built and tested against)
#   -DryRun           prints the URL, the folder and the files, and downloads nothing
#   -Verify           downloads nothing: checks the folder's files against its SHA256SUMS.txt and their signatures
#   -ZipSha256 <hex>  the archive's SHA-256 to check instead of asking GitHub for it
#   -KeepZip          keeps the downloaded archive beside the folder
#   -SkipSignatureCheck
#                     keeps files without a valid NVIDIA signature (only for a reason you have looked into)
param(
    [string]$Tag = 'v2.14.16',
    [string]$To = '',
    [switch]$DryRun,
    [switch]$Verify,
    [string]$ZipSha256 = '',
    [switch]$KeepZip,
    [switch]$SkipSignatureCheck
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest's progress bar makes it many times slower
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

# What DILIH loads from DILIH_STREAMLINE_DIR (crates/dilih-gpu/src/streamline.rs and streamline/rr.rs): Streamline's
# interposer and common plugin; the DLSS, frame generation (DLSS-G), ray reconstruction (DLSS-D), Reflex and PC
# latency (PCL: frame generation's markers) plugins; and NGX's DLSS, DLSS-G and DLSS-D networks.
$files = @(
    'sl.interposer.dll', 'sl.common.dll',
    'sl.dlss.dll', 'sl.dlss_g.dll', 'sl.dlss_d.dll', 'sl.reflex.dll', 'sl.pcl.dll',
    'nvngx_dlss.dll', 'nvngx_dlssg.dll', 'nvngx_dlssd.dll'
)
$url = "https://github.com/NVIDIA-RTX/Streamline/releases/download/$Tag/streamline-sdk-$Tag.zip"
$api = "https://api.github.com/repos/NVIDIA-RTX/Streamline/releases/tags/$Tag"
if (-not $To) { $To = Join-Path $env:LOCALAPPDATA "dilih\streamline\$Tag" }
$To = [IO.Path]::GetFullPath($To)
$sums = Join-Path $To 'SHA256SUMS.txt'

# Never into the repository: NVIDIA's licence does not let these files be committed or shipped.
$repo = [IO.Path]::GetFullPath((Split-Path $PSScriptRoot -Parent)).TrimEnd('\') + '\'
if (($To.TrimEnd('\') + '\').StartsWith($repo, [StringComparison]::OrdinalIgnoreCase)) {
    throw "$To is inside the repository ($repo): NVIDIA's files must never be committed. Choose a folder outside it (-To)."
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

# Each file there must carry a valid Authenticode signature from NVIDIA: they are loaded into the game's process.
# A file that fails is deleted, so a bad download is never used by accident.
function Assert-NvidiaSigned([string]$Folder) {
    if ($SkipSignatureCheck) { Write-Host '  signatures: not checked (-SkipSignatureCheck)' -ForegroundColor Yellow; return }
    $bad = @()
    foreach ($name in $files) {
        $file = Join-Path $Folder $name
        $sig = Get-AuthenticodeSignature -FilePath $file
        $who = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '' }
        if ($sig.Status -ne 'Valid' -or $who -notmatch 'O=NVIDIA Corporation') {
            $bad += "$name ($($sig.Status)$(if ($who) { ', ' + $who }))"
            if (-not $Verify) { Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue }
        }
    }
    if ($bad) { throw "not signed by NVIDIA$(if (-not $Verify) { ', removed' }): $($bad -join '; ')" }
    Write-Host '  signatures: all valid, signed by NVIDIA Corporation'
}

function Show-Use {
    Write-Host ''
    Write-Host 'Point DILIH at the folder, one of:'
    Write-Host "  this PowerShell window only:  `$env:DILIH_STREAMLINE_DIR = '$To'"
    Write-Host "  every new window:             setx DILIH_STREAMLINE_DIR `"$To`""
    Write-Host '  the launcher:                 Streamline folder (in the launcher window) set to that folder'
    Write-Host 'Then DLSS (DILIH_DLSS=1), frame generation (DILIH_FRAMEGEN=1) and ray reconstruction (DILIH_DLSS_RR=1) can be used.'
}

if ($DryRun) {
    Write-Host "dry run: nothing is downloaded"
    Write-Host "  release:  $url"
    Write-Host "  digest:   $(if ($ZipSha256) { $ZipSha256 } else { "asked of $api" })"
    Write-Host "  folder:   $To"
    Write-Host "  files:    $($files -join ', '), and NVIDIA's license*.txt"
    Show-Use
    return
}

if ($Verify) {
    Write-Host "Checking $To against its SHA256SUMS.txt:"
    if (-not (Test-Path -LiteralPath $sums)) { throw "no ${sums}: fetch the files first (without -Verify)" }
    $want = @{}
    foreach ($line in Get-Content -LiteralPath $sums) {
        if ($line -match '^([0-9a-f]{64})\s+(\d+)\s+(\S+)$') { $want[$Matches[3]] = @($Matches[1], [long]$Matches[2]) }
    }
    $bad = @()
    foreach ($name in $files) {
        $file = Join-Path $To $name
        if (-not (Test-Path -LiteralPath $file)) { $bad += "$name missing"; continue }
        if (-not $want.ContainsKey($name)) { $bad += "$name not in SHA256SUMS.txt"; continue }
        $size = (Get-Item -LiteralPath $file).Length
        if ($size -ne $want[$name][1]) { $bad += "$name is $size bytes, not $($want[$name][1])"; continue }
        if ((Get-Sha256 $file) -ne $want[$name][0]) { $bad += "$name has another SHA-256" }
    }
    if ($bad) { throw "the folder does not match: $($bad -join '; ')" }
    Write-Host "  sizes and SHA-256: all $($files.Count) files as fetched"
    Assert-NvidiaSigned $To
    Show-Use
    return
}

Write-Host "NVIDIA Streamline $Tag (DLSS, frame generation, ray reconstruction) from github.com/NVIDIA-RTX/Streamline:"
Write-Host "  $url"
# The archive's SHA-256, as GitHub publishes it for the release asset (its API's `digest`).
$expected = $ZipSha256.ToLowerInvariant()
if (-not $expected) {
    try {
        $release = Invoke-RestMethod -Uri $api -Headers @{ 'User-Agent' = 'get-nvidia-dlss'; 'Accept' = 'application/vnd.github+json' }
        $asset = $release.assets | Where-Object { $_.name -eq "streamline-sdk-$Tag.zip" } | Select-Object -First 1
        if ($asset -and $asset.digest -match '^sha256:([0-9a-f]{64})$') { $expected = $Matches[1] }
    } catch {
        Write-Host "  GitHub's API did not answer ($($_.Exception.Message))." -ForegroundColor Yellow
    }
    if (-not $expected) {
        Write-Host '  No SHA-256 for the archive: only the sizes and NVIDIA''s signatures are checked (-ZipSha256 gives one).' -ForegroundColor Yellow
    }
}

# Downloaded into a folder of its own, beside the target; nothing of it is run.
$work = Join-Path ([IO.Path]::GetTempPath()) ("dilih-streamline-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $work | Out-Null
$zip = Join-Path $work "streamline-sdk-$Tag.zip"
try {
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $zip $url
        if ($LASTEXITCODE -ne 0) { throw "could not download $url" }
    } else {
        Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
    }
    $got = Get-Sha256 $zip
    Write-Host ("  archive: {0:N1} MB, SHA-256 {1}" -f ((Get-Item -LiteralPath $zip).Length / 1MB), $got)
    if ($expected -and $got -ne $expected) { throw "the archive's SHA-256 is $got, GitHub says ${expected}: not used" }
    if ($expected) { Write-Host '  archive SHA-256: as GitHub publishes it' }

    # Only the files wanted, out of the archive's bin\x64 (not its development or debug builds), and NVIDIA's
    # licence texts; each one's size checked against the archive's directory.
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    New-Item -ItemType Directory -Force $To | Out-Null
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    $lines = @()
    try {
        foreach ($name in $files) {
            $entry = $archive.Entries | Where-Object { $_.FullName -match ('(^|/)bin/x64/' + [regex]::Escape($name) + '$') } | Select-Object -First 1
            if (-not $entry) { throw "the archive has no bin/x64/$name" }
            $file = Join-Path $To $name
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $file, $true)
            $size = (Get-Item -LiteralPath $file).Length
            if ($size -ne $entry.Length) { throw "$name came out $size bytes long, the archive says $($entry.Length)" }
            $lines += "{0}  {1}  {2}" -f (Get-Sha256 $file), $size, $name
            Write-Host ("  {0,-20} {1,7:N1} MB" -f $name, ($size / 1MB))
        }
        $licences = $archive.Entries | Where-Object { $_.FullName -match '^([^/]+/)?(bin/x64/)?[^/]*licen[cs]e[^/]*\.txt$' }
        foreach ($entry in $licences) {
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $To $entry.Name), $true)
        }
        Write-Host "  licences: $(@($licences).Count) license*.txt file(s) of NVIDIA's beside them: read them"
    } finally { $archive.Dispose() }
    Set-Content -LiteralPath $sums -Value $lines -Encoding ascii
    Assert-NvidiaSigned $To
    if ($KeepZip) { Move-Item -LiteralPath $zip -Destination (Split-Path $To -Parent) -Force }
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host "  in $To (SHA256SUMS.txt: sizes and SHA-256 of what was fetched; -Verify checks them again)"
Show-Use
