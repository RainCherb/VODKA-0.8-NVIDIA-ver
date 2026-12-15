#requires -Version 5.1
# Read-only: hash EXE files on disk. No process memory or command lines.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or -not [Environment]::Is64BitProcess) {
    throw 'Open a 64-bit PowerShell window on Windows.'
}
$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'SHA256SUMS.txt') -Encoding UTF8
foreach ($stem in @('vodka', 'vodka-launcher')) {
    $filename = $stem + '.exe'
    $suffix = '  ' + $filename
    $lines = @($manifest | Where-Object { $_.EndsWith($suffix, [StringComparison]::Ordinal) })
    if ($lines.Count -ne 1 -or $lines[0] -cnotmatch '^([0-9a-f]{64})  vodka(?:-launcher)?\.exe$') {
        throw "Expected one SHA-256 entry for $filename."
    }
    $expected = $Matches[1]
    $items = @(Get-Process -Name $stem -ErrorAction SilentlyContinue)
    if ($items.Count -eq 0) {
        Write-Output "$filename : NOT RUNNING"
        continue
    }
    foreach ($item in $items) {
        $label = "$filename (PID $($item.Id))"
        try {
            $file = $item.Path
            if (-not $file) { throw 'Path unavailable' }
            $actual = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
            if (-not $actual) { throw 'Hash unavailable' }
            if ($actual -eq $expected) {
                Write-Output "$label : MATCH (installed manifest)"
            } else {
                Write-Output "$label : DIFFERENT FILE"
            }
            Write-Output "  $file"
        } catch {
            Write-Output "$label : UNKNOWN (file inaccessible or process exited)"
        }
    }
}
