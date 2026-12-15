#requires -Version 7.0
# Windows integration test. Install only the pinned optional runtime in a
# disposable folder. Never load the DLL, run the game, or include it in dist.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or -not [Environment]::Is64BitProcess) {
    throw 'Test the NVIDIA runtime installer on x64 Windows.'
}
$installer = Join-Path $PSScriptRoot '../get-runtimes.ps1'
$destination = Join-Path ([IO.Path]::GetTempPath()) ('VODKA Reflex ' + [guid]::NewGuid().ToString('N'))
$expected = '4cd075c1602458f731480db39c8c84965fb15c36e77c5ecc3304a6c199a893d2'
$path = [IO.Path]::Combine($destination, 'dlss', 'nvngx_latewarp.dll')
[void](New-Item -Path $destination -ItemType Directory)
try {
    & $installer -Destination $destination -Components DLSSLATEWARP -Confirm:$false
    $files = @(Get-ChildItem -LiteralPath $destination -File -Recurse -Force)
    if ($files.Count -ne 1 -or $files[0].FullName -ne $path -or $files[0].Length -ne 931952) {
        throw 'Unexpected Frame Warp runtime installation layout.'
    }
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $expected) {
        throw 'Unexpected Frame Warp runtime SHA-256.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '^CN=NVIDIA Corporation(,|$)') {
        throw 'Invalid NVIDIA signature on the Frame Warp runtime.'
    }
    $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($path)
    $version = $info.FileMajorPart, $info.FileMinorPart, $info.FileBuildPart, $info.FilePrivatePart
    if (($version -join '.') -cne '310.7.0.0') { throw 'Unexpected Frame Warp runtime version.' }

    # Hold a read-only sharing lock: a second invocation must accept the
    # already verified file, not delete or replace it.
    $guard = [IO.File]::OpenRead($path)
    try {
        & $installer -Destination $destination -Components DLSSLATEWARP -Confirm:$false
    } finally {
        $guard.Dispose()
    }
    Write-Output 'Reflex 2 runtime verified: NVIDIA Corporation 310.7.0.0, SHA-256, repeat install. No DLL loaded.'
} finally {
    Remove-Item -LiteralPath $destination -Recurse -Force
}
