#requires -Version 5.1
# Read-only. The outer GitHub checksum covers the entire installation ZIP.
# The inner manifest covers files managed by the updater, excluding itself,
# the portable switch and the bootstrap-only WebView2 loader.
[CmdletBinding()]
param([switch]$HashesOnly)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$seen = @{}
foreach ($line in Get-Content -LiteralPath (Join-Path $root 'SHA256SUMS.txt') -Encoding UTF8) {
    if ($line -cnotmatch '^([0-9a-f]{64})  ([A-Za-z0-9._/-]+)$') { throw 'Malformed checksum record.' }
    $name = $Matches[2]
    $expected = $Matches[1]
    if ($seen.ContainsKey($name)) { throw "Duplicate record: $name" }
    $file = $root
    foreach ($segment in $name.Split('/')) {
        if (-not $segment -or $segment.EndsWith('.')) { throw "Bad path: $name" }
        $file = Join-Path $file $segment
        $meta = Get-Item -LiteralPath $file -Force
        if ($meta.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked path: $name" }
    }
    if ($meta.PSIsContainer) { throw "Expected a file: $name" }
    $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
    if ($hash -ne $expected) { throw "Checksum mismatch: $name" }
    $seen[$name] = $true
}
foreach ($name in @('vodka.exe','vodka-launcher.exe','Verify-Portable.ps1','Check-Running.ps1','README.md','LICENSE')) {
    if (-not $seen.ContainsKey($name)) { throw "Entry absent: $name" }
}
if (-not ($seen.Keys -like 'shader-replace/*.dxil')) { throw 'Missing shader files.' }
Write-Output "Managed file checksums OK: $($seen.Count)"
