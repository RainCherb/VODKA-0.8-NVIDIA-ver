#requires -Version 7.0
<#
.SYNOPSIS
Test the freshly built MSVC bundle on a Windows runner. No release is published.
.DESCRIPTION
Run only on this checkout's own build. A checksum is not a signature.
Do not use this command to decide whether strangers' executables are safe.
The CLI is probed with --version and --help; no game or network access is needed.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or -not [Environment]::Is64BitProcess) {
    throw 'The packaged runtime must be tested on x64 Windows.'
}
$root = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$dist = Join-Path $root 'dist'
$version = (Get-Content -Raw -LiteralPath (Join-Path $root 'launcher/package.json') | ConvertFrom-Json).version
$gate = Join-Path $PSScriptRoot 'check-nvidia-release.py'
& python -B $gate --repo RainCherb/VODKA-0.8-NVIDIA-ver --tag "v$version" --dist $dist
if ($LASTEXITCODE -ne 0) { throw 'Refusing to unpack a failed release candidate.' }

function Invoke-Probe([string]$Runtime, [string]$Argument) {
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $Runtime
    $start.WorkingDirectory = [IO.Path]::GetDirectoryName($Runtime)
    $start.ArgumentList.Add($Argument)
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.CreateNoWindow = $true
    $process = [Diagnostics.Process]::Start($start)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(30000)) {
            $process.Kill($true)
            $process.WaitForExit()
            throw "vodka.exe $Argument timed out."
        }
        if ($process.ExitCode -ne 0) {
            throw "vodka.exe $Argument failed ($($process.ExitCode)): $($stderr.GetAwaiter().GetResult())"
        }
        return $stdout.GetAwaiter().GetResult().Trim()
    } finally {
        $process.Dispose()
    }
}

# A new location with spaces ensures neither the working directory nor DLLs
# beside an earlier installation can hide a packaging problem.
$unpacked = Join-Path ([IO.Path]::GetTempPath()) ('VODKA candidate ' + [guid]::NewGuid().ToString('N'))
[void](New-Item -Path $unpacked -ItemType Directory -ErrorAction Stop)
try {
    Expand-Archive -LiteralPath (Join-Path $dist 'vodka-win64.zip') -DestinationPath $unpacked
    $check = Join-Path $unpacked 'Verify-Portable.ps1'
    if ((Get-FileHash -LiteralPath $check).Hash -ne (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot 'Verify-Portable.ps1')).Hash) {
        throw 'The packaged verification script does not match the checkout.'
    }
    & $check -HashesOnly
    foreach ($file in 'vodka.exe', 'vodka-launcher.exe') {
        $exe = Join-Path $unpacked $file
        $built = Join-Path $dist "vodka-win64/$file"
        if ((Get-FileHash -LiteralPath $exe).Hash -ne (Get-FileHash -LiteralPath $built).Hash) {
            throw "Staged $file differs from the packed executable."
        }
        $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
        $product = 'VODKA 0.8 - NVIDIA ver.'
        $description = if ($file -ceq 'vodka.exe') { "$product (Runtime)" } else { $product }
        if ($info.ProductName -cne $product -or $info.FileDescription -cne $description) {
            throw "$file has incorrect Windows product or description: $($info.ProductName) / $($info.FileDescription)"
        }
        foreach ($kind in 'File', 'Product') {
            $parts = foreach ($part in 'Major', 'Minor', 'Build', 'Private') {
                $info.("${kind}${part}Part")
            }
            if (($parts -join '.') -cne "$version.0") { throw "$file has incorrect $kind version: $parts" }
        }
    }
    $runtime = Join-Path $unpacked 'vodka.exe'
    $reported = Invoke-Probe $runtime '--version'
    if ($reported -cne "vodka $version") { throw "Unexpected runtime identity: $reported" }
    $usage = Invoke-Probe $runtime '--help'
    if ($usage -cnotmatch '(?m)^Usage: vodka(?:\.exe)? ' -or $usage -cnotmatch '(?m)^\s+run\s') {
        throw 'The packaged CLI does not advertise the run command.'
    }
    # Exercise the actual user-facing verifier on this disposable extraction,
    # after all native probes. Never edit the ZIP or the staged release files.
    $manifest = Join-Path $unpacked 'SHA256SUMS.txt'
    $lines = [IO.File]::ReadAllLines($manifest)
    [IO.File]::WriteAllLines($manifest, [string[]]($lines -cnotlike '*  licenses/Archivo-OFL.txt'), [Text.Encoding]::ASCII)
    try {
        & $check -HashesOnly
        throw 'Verification accepted a truncated list of managed files.'
    } catch {
        if ($_.Exception.Message -cne 'Entry absent: licenses/Archivo-OFL.txt') { throw }
    }
    $line = ($lines -clike '*  shader-replace/*.dxil')[0]
    $shader = Join-Path $unpacked $line.Substring(66)
    [IO.File]::WriteAllText($shader, 'fixture')
    $new = (Get-FileHash -LiteralPath $shader -Algorithm SHA256).Hash.ToLowerInvariant()
    $lines[[Array]::IndexOf($lines, $line)] = $new + $line.Substring(64)
    [IO.File]::WriteAllLines($manifest, $lines, [Text.Encoding]::ASCII)
    try {
        & $check -HashesOnly
        throw 'Verification accepted a wrong shader with updated file hashes.'
    } catch {
        if ($_.Exception.Message -cne 'Shader pack fingerprint mismatch.') { throw }
    }
    Write-Output "MSVC portable smoke test passed: $reported. No game launched."
} finally {
    Remove-Item -LiteralPath $unpacked -Recurse -Force
}
