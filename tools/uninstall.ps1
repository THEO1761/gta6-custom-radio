<#
.SYNOPSIS
    Safely uninstalls GTA VI Custom Radio in either Game Root Proxy mode or Launcher Mods mode.
.DESCRIPTION
    Compatible with Windows PowerShell 5.1+.
    - Proxy mode (-GameDir): Verifies libHttpClient.GDK.orig.dll exists, checks its SHA-256
      against CustomRadio\install_receipt.json (when present), restores libHttpClient.GDK.dll,
      verifies the restored SHA-256 matches, and removes libHttpClient.GDK.orig.dll only after
      a verified restore. Preserves custom_radio.toml and CustomRadio\ playlists unless
      -RemoveConfig is specified.
    - Mods mode (-ModsDir): Removes gta6_custom_radio.dll cleanly while preserving user config
      and playlists unless -RemoveConfig is specified.
#>
[CmdletBinding(DefaultParameterSetName = 'Proxy')]
param(
    [Parameter(Mandatory = $true, ParameterSetName = 'Proxy')]
    [ValidateNotNullOrEmpty()]
    [string]$GameDir,

    [Parameter(Mandatory = $true, ParameterSetName = 'Mods')]
    [ValidateNotNullOrEmpty()]
    [string]$ModsDir,

    [Parameter()]
    [switch]$RemoveConfig
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-LowerSha256 {
    param([Parameter(Mandatory = $true)][string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $stream = $null
    try {
        $stream = [System.IO.File]::OpenRead($Path)
        $hashBytes = $sha.ComputeHash($stream)
        return ([System.BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()
    }
    finally {
        if ($null -ne $stream) { $stream.Dispose() }
        $sha.Dispose()
    }
}

function Get-CanonicalFullPath {
    param([Parameter(Mandatory = $true)][string]$Path)
    return $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
}

function Get-JsonPropertyValue {
    param(
        [AllowNull()]$Object,
        [Parameter(Mandatory = $true)][string]$Name
    )
    if ($null -eq $Object) {
        return $null
    }
    $prop = $Object.PSObject.Properties[$Name]
    if ($null -eq $prop) {
        return $null
    }
    return $prop.Value
}

function Remove-OptionalConfigAndData {
    param(
        [Parameter(Mandatory = $true)][string]$BaseDir,
        [Parameter(Mandatory = $true)][string]$ReceiptPath,
        [Parameter(Mandatory = $true)][string]$CustomRadioDir,
        [Parameter(Mandatory = $true)][bool]$ShouldRemoveConfig
    )

    if (Test-Path -LiteralPath $ReceiptPath -PathType Leaf) {
        Remove-Item -LiteralPath $ReceiptPath -Force
    }

    if ($ShouldRemoveConfig) {
        $configPath = Join-Path $BaseDir 'custom_radio.toml'
        if (Test-Path -LiteralPath $configPath -PathType Leaf) {
            Remove-Item -LiteralPath $configPath -Force
            Write-Host "Removed config: $configPath"
        }
        if (Test-Path -LiteralPath $CustomRadioDir -PathType Container) {
            Remove-Item -LiteralPath $CustomRadioDir -Recurse -Force
            Write-Host "Removed CustomRadio folder: $CustomRadioDir"
        }
    }
    else {
        Write-Host "Preserved user configuration and playlists in: $BaseDir"
    }
}

try {
    if ($PSCmdlet.ParameterSetName -eq 'Proxy') {
        if (-not (Test-Path -LiteralPath $GameDir -PathType Container)) {
            throw "Game directory not found: $GameDir"
        }
        $resolvedGameDir = Get-CanonicalFullPath -Path $GameDir

        $origDll = Join-Path $resolvedGameDir 'libHttpClient.GDK.orig.dll'
        $targetDll = Join-Path $resolvedGameDir 'libHttpClient.GDK.dll'
        $customRadioDir = Join-Path $resolvedGameDir 'CustomRadio'
        $receiptPath = Join-Path $customRadioDir 'install_receipt.json'

        if (-not (Test-Path -LiteralPath $origDll -PathType Leaf)) {
            throw "Backup DLL not found ($origDll). Refusing to modify libHttpClient.GDK.dll."
        }

        $origHash = Get-LowerSha256 -Path $origDll
        $expectedHash = $origHash

        if (Test-Path -LiteralPath $receiptPath -PathType Leaf) {
            $receipt = Get-Content -LiteralPath $receiptPath -Raw -Encoding UTF8 | ConvertFrom-Json
            $receiptHash = Get-JsonPropertyValue -Object $receipt -Name 'orig_sha256'
            if (-not [string]::IsNullOrWhiteSpace([string]$receiptHash)) {
                $expectedHash = ([string]$receiptHash).ToLowerInvariant()
                if ($origHash -ne $expectedHash) {
                    throw "Backup DLL SHA-256 ($origHash) does not match install_receipt.json ($expectedHash). Aborting restore."
                }
            }
        }

        Copy-Item -LiteralPath $origDll -Destination $targetDll -Force
        $restoredHash = Get-LowerSha256 -Path $targetDll
        if ($restoredHash -ne $expectedHash) {
            throw "Restored libHttpClient.GDK.dll SHA-256 ($restoredHash) failed verification against $expectedHash. Backup preserved at $origDll."
        }

        Remove-Item -LiteralPath $origDll -Force
        Write-Host "Restored stock DLL -> $targetDll (verified SHA-256: $restoredHash)"
        Write-Host "Removed backup DLL:   $origDll"

        Remove-OptionalConfigAndData `
            -BaseDir $resolvedGameDir `
            -ReceiptPath $receiptPath `
            -CustomRadioDir $customRadioDir `
            -ShouldRemoveConfig $RemoveConfig.IsPresent

        exit 0
    }
    else {
        if (-not (Test-Path -LiteralPath $ModsDir -PathType Container)) {
            throw "Mods directory not found: $ModsDir"
        }
        $resolvedModsDir = Get-CanonicalFullPath -Path $ModsDir

        $modDll = Join-Path $resolvedModsDir 'gta6_custom_radio.dll'
        $customRadioDir = Join-Path $resolvedModsDir 'CustomRadio'
        $receiptPath = Join-Path $customRadioDir 'install_receipt.json'

        if (Test-Path -LiteralPath $modDll -PathType Leaf) {
            Remove-Item -LiteralPath $modDll -Force
            Write-Host "Removed launcher mod DLL: $modDll"
        }
        else {
            Write-Host "Launcher mod DLL already absent: $modDll"
        }

        Remove-OptionalConfigAndData `
            -BaseDir $resolvedModsDir `
            -ReceiptPath $receiptPath `
            -CustomRadioDir $customRadioDir `
            -ShouldRemoveConfig $RemoveConfig.IsPresent

        exit 0
    }
}
catch {
    Write-Error $_.Exception.Message -ErrorAction Continue
    exit 1
}
