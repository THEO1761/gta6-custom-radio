<#
.SYNOPSIS
    Installs GTA VI Custom Radio in either Game Root Proxy mode or Launcher Mods mode.
.DESCRIPTION
    Compatible with Windows PowerShell 5.1+.
    - Proxy mode (-GameDir): Validates game_scarlett_master.exe and libHttpClient.GDK.dll,
      creates a single-shot backup libHttpClient.GDK.orig.dll (never overwriting an existing
      backup), writes CustomRadio\install_receipt.json with the original SHA-256, installs the
      proxy DLL, and seeds custom_radio.toml only if absent.
    - Mods mode (-ModsDir): Installs gta6_custom_radio.dll into a launcher mods directory
      (e.g. Vodka/Larp mods\) with zero edits to the game root directory.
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
    [string]$DllPath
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

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Content
    )
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $utf8NoBom)
}

function Get-CanonicalFullPath {
    param([Parameter(Mandatory = $true)][string]$Path)
    return $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
}

function Copy-FileIfDistinct {
    param(
        [Parameter(Mandatory = $true)][string]$SourcePath,
        [Parameter(Mandatory = $true)][string]$DestPath
    )
    $srcFull = Get-CanonicalFullPath -Path $SourcePath
    $dstFull = Get-CanonicalFullPath -Path $DestPath
    if ($srcFull.Equals($dstFull, [System.StringComparison]::OrdinalIgnoreCase)) {
        return
    }
    Copy-Item -LiteralPath $srcFull -Destination $dstFull -Force
}

function Resolve-SourceDllPath {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "Specified -DllPath does not exist: $ExplicitPath"
        }
        return (Get-CanonicalFullPath -Path $ExplicitPath)
    }

    $repoRoot = Split-Path -Parent $PSScriptRoot
    $candidates = @(
        (Join-Path $PSScriptRoot 'proxy_libhttpclient.dll'),
        (Join-Path $PSScriptRoot 'libHttpClient.GDK.dll'),
        (Join-Path $PSScriptRoot 'gta6_custom_radio.dll'),
        (Join-Path $repoRoot 'target\release\proxy_libhttpclient.dll'),
        (Join-Path $repoRoot 'target\release\libHttpClient.GDK.dll')
    )

    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return (Get-CanonicalFullPath -Path $candidate)
        }
    }

    throw "Could not locate release DLL. Build with 'cargo build --release --workspace' or pass -DllPath."
}

function Resolve-ExampleConfigPath {
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $candidates = @(
        (Join-Path $repoRoot 'config\custom_radio.example.toml'),
        (Join-Path $PSScriptRoot 'config\custom_radio.example.toml'),
        (Join-Path $PSScriptRoot 'custom_radio.example.toml')
    )

    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return (Get-CanonicalFullPath -Path $candidate)
        }
    }

    return $null
}

function Initialize-RadioScaffold {
    param(
        [Parameter(Mandatory = $true)][string]$BaseDir,
        [string]$ExampleConfigPath
    )

    $customRadioDir = Join-Path $BaseDir 'CustomRadio'
    if (-not (Test-Path -LiteralPath $customRadioDir -PathType Container)) {
        if (Test-Path -LiteralPath $customRadioDir -PathType Leaf) {
            throw "Cannot create CustomRadio directory because a file exists at: $customRadioDir"
        }
        New-Item -ItemType Directory -Path $customRadioDir -Force | Out-Null
    }

    $configDest = Join-Path $BaseDir 'custom_radio.toml'
    if (-not (Test-Path -LiteralPath $configDest -PathType Leaf)) {
        if ($null -ne $ExampleConfigPath) {
            Copy-Item -LiteralPath $ExampleConfigPath -Destination $configDest
            Write-Host "Seeded default config: $configDest"
        }
        else {
            Write-Warning "custom_radio.example.toml not found; skipped seeding $configDest"
        }
    }
    else {
        Write-Host "Preserved existing config: $configDest"
    }

    return $customRadioDir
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

try {
    $sourceDll = Resolve-SourceDllPath -ExplicitPath $DllPath
    $exampleConfig = Resolve-ExampleConfigPath
    $nowUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')

    if ($PSCmdlet.ParameterSetName -eq 'Proxy') {
        if (-not (Test-Path -LiteralPath $GameDir -PathType Container)) {
            throw "Game directory not found: $GameDir"
        }
        $resolvedGameDir = Get-CanonicalFullPath -Path $GameDir

        $gameExe = Join-Path $resolvedGameDir 'game_scarlett_master.exe'
        if (-not (Test-Path -LiteralPath $gameExe -PathType Leaf)) {
            throw "Missing game_scarlett_master.exe in GameDir: $resolvedGameDir"
        }

        $targetDll = Join-Path $resolvedGameDir 'libHttpClient.GDK.dll'
        if (-not (Test-Path -LiteralPath $targetDll -PathType Leaf)) {
            throw "Missing stock libHttpClient.GDK.dll in GameDir: $resolvedGameDir"
        }

        $origDll = Join-Path $resolvedGameDir 'libHttpClient.GDK.orig.dll'
        $customRadioDir = Initialize-RadioScaffold -BaseDir $resolvedGameDir -ExampleConfigPath $exampleConfig
        $receiptPath = Join-Path $customRadioDir 'install_receipt.json'

        $existingReceipt = $null
        if (Test-Path -LiteralPath $receiptPath -PathType Leaf) {
            try {
                $existingReceipt = Get-Content -LiteralPath $receiptPath -Raw -Encoding UTF8 | ConvertFrom-Json
            }
            catch {
                Write-Warning "Existing install_receipt.json could not be parsed and will be refreshed."
                $existingReceipt = $null
            }
        }

        $origSha256 = $null
        $origBackedUpAt = $null

        if (Test-Path -LiteralPath $origDll -PathType Leaf) {
            # CRITICAL: Never overwrite an existing libHttpClient.GDK.orig.dll backup.
            $diskOrigSha256 = Get-LowerSha256 -Path $origDll
            $savedOrigSha256 = Get-JsonPropertyValue -Object $existingReceipt -Name 'orig_sha256'
            $savedBackedUpAt = Get-JsonPropertyValue -Object $existingReceipt -Name 'orig_backed_up_at'

            if (-not [string]::IsNullOrWhiteSpace([string]$savedOrigSha256)) {
                $origSha256 = ([string]$savedOrigSha256).ToLowerInvariant()
                if ($origSha256 -ne $diskOrigSha256) {
                    Write-Warning "Existing libHttpClient.GDK.orig.dll hash ($diskOrigSha256) differs from receipt ($origSha256); keeping backup and original receipt untouched."
                }
            }
            else {
                $origSha256 = $diskOrigSha256
            }

            if (-not [string]::IsNullOrWhiteSpace([string]$savedBackedUpAt)) {
                $origBackedUpAt = [string]$savedBackedUpAt
            }
            else {
                $origBackedUpAt = $nowUtc
            }

            Write-Host "Preserved existing backup: $origDll (SHA-256: $origSha256)"
        }
        else {
            Copy-Item -LiteralPath $targetDll -Destination $origDll
            $origSha256 = Get-LowerSha256 -Path $origDll
            $origBackedUpAt = $nowUtc
            Write-Host "Backed up stock DLL -> $origDll (SHA-256: $origSha256)"
        }

        Copy-FileIfDistinct -SourcePath $sourceDll -DestPath $targetDll
        $installedSha256 = Get-LowerSha256 -Path $targetDll

        $receipt = [ordered]@{
            schema_version       = 1
            mode                 = 'proxy'
            target_dir           = $resolvedGameDir
            target_dll           = $targetDll
            orig_backup_dll      = $origDll
            orig_sha256          = $origSha256
            orig_backed_up_at    = $origBackedUpAt
            installed_dll_sha256 = $installedSha256
            installed_at         = $nowUtc
        }

        $receiptJson = $receipt | ConvertTo-Json -Depth 4
        Write-Utf8NoBom -Path $receiptPath -Content $receiptJson

        Write-Host "Installed proxy DLL: $targetDll (SHA-256: $installedSha256)"
        Write-Host "Recorded receipt:    $receiptPath"
        exit 0
    }
    else {
        if (Test-Path -LiteralPath $ModsDir -PathType Leaf) {
            throw "ModsDir points to a file instead of a directory: $ModsDir"
        }
        if (-not (Test-Path -LiteralPath $ModsDir -PathType Container)) {
            New-Item -ItemType Directory -Path $ModsDir -Force | Out-Null
        }
        $resolvedModsDir = Get-CanonicalFullPath -Path $ModsDir

        $targetDll = Join-Path $resolvedModsDir 'gta6_custom_radio.dll'
        Copy-FileIfDistinct -SourcePath $sourceDll -DestPath $targetDll
        $installedSha256 = Get-LowerSha256 -Path $targetDll

        $customRadioDir = Initialize-RadioScaffold -BaseDir $resolvedModsDir -ExampleConfigPath $exampleConfig
        $receiptPath = Join-Path $customRadioDir 'install_receipt.json'

        $receipt = [ordered]@{
            schema_version       = 1
            mode                 = 'mods'
            target_dir           = $resolvedModsDir
            target_dll           = $targetDll
            installed_dll_sha256 = $installedSha256
            installed_at         = $nowUtc
        }

        $receiptJson = $receipt | ConvertTo-Json -Depth 4
        Write-Utf8NoBom -Path $receiptPath -Content $receiptJson

        Write-Host "Installed launcher mod DLL: $targetDll (SHA-256: $installedSha256)"
        Write-Host "Recorded receipt:           $receiptPath"
        exit 0
    }
}
catch {
    Write-Error $_.Exception.Message -ErrorAction Continue
    exit 1
}
