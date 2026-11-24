$ErrorActionPreference = 'Stop'
$bundle = Join-Path (Split-Path $PSScriptRoot -Parent) 'bin\windows-x64'
foreach ($line in Get-Content -LiteralPath (Join-Path $bundle 'SHA256SUMS.txt')) {
    if ($line -notmatch '^([0-9a-f]{64})  (MACCA CL\.exe|macca-cl\.exe)$') { throw "Invalid checksum entry: $line" }
    $expected, $name = $Matches[1], $Matches[2]
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $actual = [BitConverter]::ToString($sha.ComputeHash([IO.File]::ReadAllBytes((Join-Path $bundle $name)))).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
    if ($actual -ne $expected) { throw "Checksum mismatch: $name" }
    Write-Host "SHA256 OK: $name"
}
if (@(Get-Content -LiteralPath (Join-Path $bundle 'SHA256SUMS.txt')).Count -ne 2) { throw 'Both executable hashes are required.' }
