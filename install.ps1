param(
    [string]$Version,
    [string]$Repo = "DanielHauge/h5v",
    [string]$InstallDir = $env:H5V_INSTALL_DIR,
    [switch]$DryRun,
    [switch]$NoModifyPath
)

$ErrorActionPreference = "Stop"

function Get-DefaultInstallDir() {
    if ($env:LOCALAPPDATA) {
        return (Join-Path $env:LOCALAPPDATA "Programs\h5v\bin")
    }

    if ($env:USERPROFILE) {
        return (Join-Path $env:USERPROFILE "AppData\Local\Programs\h5v\bin")
    }

    return (Join-Path $HOME "AppData\Local\Programs\h5v\bin")
}

function Test-PathEntry([string]$Candidate, [string[]]$Entries) {
    $normalizedCandidate = $Candidate.Replace('/', '\').TrimEnd('\')
    foreach ($entry in $Entries) {
        if ($entry.Replace('/', '\').TrimEnd('\') -ieq $normalizedCandidate) {
            return $true
        }
    }

    return $false
}

function Get-UserPath() {
    if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
        throw "Persistent User PATH setup is supported only on Windows."
    }
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
    if ($null -eq $key) { return $null }
    try {
        # Read raw REG_EXPAND_SZ text, not expanded %VARIABLE% references.
        $value = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -ne $value -and $value -isnot [string]) {
            throw "User PATH is not a string registry value."
        }
        return $value
    } finally {
        $key.Dispose()
    }
}

function Set-UserPath([string]$Value) {
    if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
        throw "Persistent User PATH setup is supported only on Windows."
    }
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        # Retain the value kind as well as the text so references keep working.
        $kind = if ($key.GetValueNames() -contains 'Path') {
            $key.GetValueKind('Path')
        } else {
            [Microsoft.Win32.RegistryValueKind]::ExpandString
        }
        if ($kind -ne [Microsoft.Win32.RegistryValueKind]::String -and
            $kind -ne [Microsoft.Win32.RegistryValueKind]::ExpandString) {
            throw "User PATH is not a string registry value."
        }
        $key.SetValue('Path', $Value, $kind)
    } finally {
        if ($null -ne $key) { $key.Dispose() }
    }
}

function Add-PathEntry([string]$PathText, [string]$PathEntry) {
    # Keep the original text, including empty entries and unexpanded references.
    [string[]]$entries = @($PathText -split ';')
    if (Test-PathEntry $PathEntry $entries) {
        return $PathText
    }
    if (-not $PathText -or $PathText.EndsWith(';')) {
        return "$PathText$PathEntry"
    }
    return "$PathText;$PathEntry"
}

function Add-UserPathEntry([string]$PathEntry, [switch]$NoModifyPath) {
    $persistentStatus = "skipped (-NoModifyPath)"
    if (-not $NoModifyPath) {
        try {
            $userPath = Get-UserPath
            $newUserPath = Add-PathEntry $userPath $PathEntry
            if ($newUserPath -cne $userPath) {
                Set-UserPath $newUserPath
                $persistentStatus = "updated (User only)"
            } else {
                $persistentStatus = "already present (User)"
            }
        } catch {
            $persistentStatus = "FAILED: $($_.Exception.Message)"
            Write-Warning "h5v is installed, but persistent PATH setup failed. Use the full path or the manual recovery below." -WarningAction Continue
        }
    }

    # This process only; never persist the combined inherited process PATH.
    try {
        $env:PATH = Add-PathEntry $env:PATH $PathEntry
        $processStatus = "install directory present (existing precedence preserved)"
    } catch {
        $processStatus = "FAILED: $($_.Exception.Message)"
        Write-Warning "h5v is installed, but current-process PATH setup failed." -WarningAction Continue
    }
    return [pscustomobject]@{ Persistent = $persistentStatus; Process = $processStatus }
}

function ConvertTo-PowerShellLiteral([string]$Value) {
    return "'" + $Value.Replace("'", "''") + "'"
}

function Get-H5vCommand() {
    return Get-Command h5v -ErrorAction SilentlyContinue
}

function Write-InstallReport([string]$InstalledPath, $PathStatus) {
    Write-Host "Installed h5v to $InstalledPath"
    Write-Host "Persistent PATH: $($PathStatus.Persistent)"
    Write-Host "Current-process PATH: $($PathStatus.Process)"
    try {
        $command = Get-H5vCommand
        if ($command) {
            if ($command.CommandType -eq 'Application' -and
                (Test-PathEntry $InstalledPath @($command.Path))) {
                Write-Host "Command resolution: h5v resolves to the newly installed binary ($InstalledPath)."
            } else {
                Write-Host "Command resolution: h5v is shadowed by existing $($command.CommandType): $($command.Definition)"
            }
        } else {
            Write-Host "Command resolution: h5v is not currently resolvable."
        }
    } catch {
        Write-Warning "Could not check command resolution: $($_.Exception.Message)" -WarningAction Continue
    }
    $quotedBinary = ConvertTo-PowerShellLiteral $InstalledPath
    $quotedDir = ConvertTo-PowerShellLiteral (Split-Path -Parent $InstalledPath)
    Write-Host "Always invoke this binary directly: & $quotedBinary"
    Write-Host "Manual activation in another PowerShell terminal (appends; does not override a shadowing command):"
    Write-Host ('  $env:PATH = $env:PATH + '';'' + ' + $quotedDir)
    if ($PathStatus.Persistent -like 'FAILED:*') {
        Write-Host "Manual persistent recovery: in Windows Environment Variables, append $quotedDir to your User Path (not System Path); keep all existing entries."
    }
    Write-Host "Only this PowerShell process was updated. Parent processes and existing terminals are not universally updated; activate manually, or sign out and back in to refresh inherited User PATH."
}

function Normalize-Version([string]$Value) {
    if ($Value.StartsWith("v")) {
        return $Value.Substring(1)
    }
    return $Value
}

function Get-LatestTag([string]$Repository) {
    $headers = @{ "User-Agent" = "h5v-installer" }
    return (Invoke-RestMethod -Headers $headers -Uri "https://api.github.com/repos/$Repository/releases/latest").tag_name
}

function Invoke-H5vInstall {
    param(
        [string]$Version,
        [string]$Repo = "DanielHauge/h5v",
        [string]$InstallDir = $env:H5V_INSTALL_DIR,
        [switch]$DryRun,
        [switch]$NoModifyPath
    )

    if (-not $InstallDir) {
        $InstallDir = Get-DefaultInstallDir
    }
    $InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)

    $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    switch ($arch) {
        "X64" { $target = "x86_64-pc-windows-msvc" }
        "Arm64" { throw "Windows ARM64 installers are not published yet." }
        default { throw "Unsupported Windows architecture: $arch" }
    }

    if ($Version) {
        $normalizedVersion = Normalize-Version $Version
        $tag = "v$normalizedVersion"
    } else {
        $tag = Get-LatestTag $Repo
        $normalizedVersion = Normalize-Version $tag
    }

    $archive = "h5v-$target-v$normalizedVersion.zip"
    $checksum = "$archive.sha256"
    $archiveUrl = "https://github.com/$Repo/releases/download/$tag/$archive"
    $checksumUrl = "https://github.com/$Repo/releases/download/$tag/$checksum"

    if ($DryRun) {
        Write-Host "Repository: $Repo"
        Write-Host "Version: $normalizedVersion"
        Write-Host "Target: $target"
        Write-Host "Install dir: $InstallDir"
        Write-Host "Archive URL: $archiveUrl"
        Write-Host "Persistent PATH: $(if ($NoModifyPath) { 'disabled (-NoModifyPath)' } else { 'append install directory to User PATH if absent' })"
        Write-Host "Dry run: no files, environment variables, or registry values changed."
        return
    }

    $tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("h5v-install-" + [guid]::NewGuid().ToString())
    New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

    try {
        $archivePath = Join-Path $tmpDir $archive
        $checksumPath = Join-Path $tmpDir $checksum

        Invoke-WebRequest -Headers @{ "User-Agent" = "h5v-installer" } -Uri $archiveUrl -OutFile $archivePath
        Invoke-WebRequest -Headers @{ "User-Agent" = "h5v-installer" } -Uri $checksumUrl -OutFile $checksumPath

        $expectedHash = (Get-Content -LiteralPath $checksumPath -Raw).Split()[0].ToLowerInvariant()
        $actualHash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($expectedHash -ne $actualHash) {
            throw "SHA256 mismatch for $archive"
        }

        Expand-Archive -LiteralPath $archivePath -DestinationPath $tmpDir -Force
        $sourceDir = Join-Path $tmpDir "h5v-$target-v$normalizedVersion"

        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        $installedPath = Join-Path $InstallDir "h5v.exe"
        Copy-Item -LiteralPath (Join-Path $sourceDir "h5v.exe") -Destination $installedPath -Force
        $pathStatus = Add-UserPathEntry $InstallDir -NoModifyPath:$NoModifyPath
        Write-InstallReport $installedPath $pathStatus
    } finally {
        Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Invoke-H5vInstall -Version $Version -Repo $Repo -InstallDir $InstallDir -DryRun:$DryRun -NoModifyPath:$NoModifyPath
