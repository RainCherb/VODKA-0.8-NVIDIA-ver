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
    $seen[$name] = $expected
}

# A truncated manifest must not turn a partial update into a clean install.
# Only managed files are checked: saves, settings and optional runtimes are
# intentionally outside this contract.
$required = @(
    'vodka.exe', 'vodka-launcher.exe', 'Verify-Portable.ps1', 'Check-Running.ps1',
    'README.md', 'LICENSE', 'CHANGELOG.md', 'START-RU.txt', 'docs/release-rtx-ru.md',
    'scripts/get-runtimes.ps1', 'tools/benchmark/Compare-Frames.html',
    'tools/benchmark/README-RU.txt', 'tools/benchmark/compare.py',
    'linux/run.sh', 'linux/setup.sh', 'linux/common.sh', 'linux/README.md',
    'licenses/Archivo-OFL.txt', 'licenses/D3D12MA-LICENSE.txt', 'licenses/D3D12MA-NOTICES.txt',
    'licenses/Opus-COPYING.txt', 'licenses/VI-Ultrawide-CREDITS.txt', 'licenses/libdeflate-COPYING.txt'
)
foreach ($name in $required) {
    if ($seen.Keys -cnotcontains $name) { throw "Entry absent: $name" }
}
$prefix = 'shader-replace/'
[string[]]$shaders = @($seen.Keys -clike "$prefix*")
if ($shaders.Count -ne 182 -or $seen.Count -ne ($required.Count + $shaders.Count)) {
    throw 'Unexpected portable manifest contents.'
}

# Match the launcher fingerprint: ordinal relative path, NUL, raw hash.
# Convert.FromHexString is not available in Windows PowerShell 5.1.
[Array]::Sort($shaders, [StringComparer]::Ordinal)
$buffer = [IO.MemoryStream]::new()
try {
    foreach ($name in $shaders) {
        $path = [Text.Encoding]::ASCII.GetBytes($name.Substring($prefix.Length))
        $buffer.Write($path, 0, $path.Length)
        $buffer.WriteByte(0)
        $digest = $seen[$name]
        for ($i = 0; $i -lt 64; $i += 2) {
            $buffer.WriteByte([Convert]::ToByte($digest.Substring($i, 2), 16))
        }
    }
    $buffer.Position = 0
    $pack = (Get-FileHash -InputStream $buffer -Algorithm SHA256).Hash
    if ($pack -ne '0fa6e8f72eff21e413135767c7817a0e5c7a4218c5299b8c17e45dd4eca0fbd5') {
        throw 'Shader pack fingerprint mismatch.'
    }
} finally {
    $buffer.Dispose()
}
Write-Output "Managed file checksums OK: $($seen.Count)"
