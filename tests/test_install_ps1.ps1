# No dependencies and no real persistent PATH access, including save/restore.
$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path -Parent $PSScriptRoot) 'install.ps1'
$root = Join-Path ([IO.Path]::GetTempPath()) ("h5v-ps-tests-" + [guid]::NewGuid())
$originalProcessPath = $env:PATH
$script:passed = 0

function Assert-Equal($Actual, $Expected, [string]$Message) {
    if ($Actual -cne $Expected) {
        throw "$Message`nExpected: <$Expected>`nActual: <$Actual>"
    }
}

function Assert-True($Value, [string]$Message) {
    if (-not $Value) { throw $Message }
}

function Test-Case([string]$Name, [scriptblock]$Body) {
    $savedProcessPath = $env:PATH
    try {
        & $Body
        $script:passed++
        Write-Host "PASS: $Name"
    } finally {
        $env:PATH = $savedProcessPath
    }
}

try {
    # Loading the installer through its dry-run path must not create anything.
    $loadPath = Join-Path $root 'load-only'
    . $installer -Version '1.2.3' -InstallDir $loadPath -DryRun
    Assert-Equal $env:PATH $originalProcessPath 'Dry-run loading changed process PATH'
    Assert-True (-not (Test-Path -LiteralPath $root)) 'Dry run created files'

    # These private I/O seams are replaced before any non-dry-run invocation.
    function Get-UserPath {
        $script:reads++
        if ($script:failRead) { throw 'mock User PATH read failure' }
        return $script:userPath
    }
    function Set-UserPath([string]$Value) {
        $script:writes++
        if ($script:failWrite) { throw 'mock User PATH write failure' }
        $script:userPath = $Value
    }
    function Get-H5vCommand {
        if ($script:nativeResolution) {
            return Get-Command h5v -ErrorAction SilentlyContinue
        }
        return $script:resolvedCommand
    }
    function Reset-Mocks {
        $script:userPath = ''
        $script:reads = 0
        $script:writes = 0
        $script:downloads = 0
        $script:failRead = $false
        $script:failWrite = $false
        $script:failDownload = $false
        $script:badHash = $false
        $script:nativeResolution = $false
        $script:resolvedCommand = $null
    }
    Reset-Mocks

    Test-Case 'empty, single, and multiple User PATH entries append intact' {
        foreach ($before in @('', 'C:\one', 'C:\one;C:\two')) {
            Reset-Mocks
            $script:userPath = $before
            $env:PATH = 'C:\inherited-machine;C:\session-only'
            $status = Add-UserPathEntry 'C:\h5v'
            $expected = if ($before) { "$before;C:\h5v" } else { 'C:\h5v' }
            Assert-Equal $script:userPath $expected 'Incorrect User PATH'
            Assert-Equal $script:writes 1 'Expected exactly one persistent write'
            Assert-Equal $env:PATH 'C:\inherited-machine;C:\session-only;C:\h5v' 'Process PATH lost precedence'
            Assert-Equal $status.Persistent 'updated (User only)' 'Wrong persistent status'
        }
    }

    Test-Case 'case and trailing separators do not duplicate entries' {
        foreach ($before in @('c:\H5V\', 'C:/H5V/', 'C:\first;c:\H5V\\;C:\last')) {
            Reset-Mocks
            $script:userPath = $before
            $env:PATH = $before
            $status = Add-UserPathEntry 'C:\h5v'
            Assert-Equal $script:userPath $before 'Duplicate changed User PATH'
            Assert-Equal $env:PATH $before 'Duplicate changed process PATH'
            Assert-Equal $script:writes 0 'Duplicate caused a persistent write'
            Assert-Equal $status.Persistent 'already present (User)' 'Wrong duplicate status'
        }
    }

    Test-Case 'empty entries, references, spaces, and original spelling survive' {
        Reset-Mocks
        $before = ';%LOCALAPPDATA%\Tools;;C:\Mixed Case\;'
        $script:userPath = $before
        $null = Add-UserPathEntry 'C:\h5v'
        Assert-Equal $script:userPath ($before + 'C:\h5v') 'Original PATH text was normalized or lost'
    }

    Test-Case 'opt-out skips persistent reads and writes but activates this process' {
        Reset-Mocks
        $script:failRead = $true
        $script:failWrite = $true
        $env:PATH = ''
        $status = Add-UserPathEntry 'C:\h5v' -NoModifyPath
        Assert-Equal $script:reads 0 'Opt-out read User PATH'
        Assert-Equal $script:writes 0 'Opt-out wrote User PATH'
        Assert-Equal $env:PATH 'C:\h5v' 'Opt-out did not activate process PATH'
        Assert-Equal $status.Persistent 'skipped (-NoModifyPath)' 'Opt-out status missing'
    }

    Test-Case 'optional configuration read and write failures still activate process' {
        foreach ($failure in @('failRead', 'failWrite')) {
            Reset-Mocks
            Set-Variable -Name $failure -Scope Script -Value $true
            $env:PATH = 'C:\old'
            $status = Add-UserPathEntry 'C:\h5v'
            Assert-True ($status.Persistent -like 'FAILED:*') 'Failure was not reported'
            Assert-Equal $script:userPath '' 'Failed configuration changed mock User PATH'
            Assert-Equal $env:PATH 'C:\old;C:\h5v' 'Configuration failure prevented process activation'
        }
    }

    Test-Case 'PowerShell invocation quoting round-trips arbitrary literal paths' {
        $path = "C:\space [literal]\O'Brien`$`` & tools\h5v.exe"
        $literal = ConvertTo-PowerShellLiteral $path
        Assert-Equal (& ([scriptblock]::Create($literal))) $path 'Quoted path did not round-trip'
    }

    New-Item -ItemType Directory -Path $root -Force | Out-Null
    $fixture = Join-Path $root 'fixture'
    $package = Join-Path $fixture 'h5v-x86_64-pc-windows-msvc-v1.2.3'
    New-Item -ItemType Directory -Path $package -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $package 'h5v.exe') -Value 'test binary' -NoNewline
    $script:fixtureZip = Join-Path $root 'fixture.zip'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($fixture, $script:fixtureZip)
    $script:fixtureHash = (Get-FileHash -LiteralPath $script:fixtureZip -Algorithm SHA256).Hash

    function Invoke-WebRequest {
        param($Headers, [string]$Uri, [string]$OutFile)
        $script:downloads++
        if ($script:failDownload) { throw 'mock download failure' }
        if ($Uri.EndsWith('.sha256')) {
            $hash = if ($script:badHash) { '0' * 64 } else { $script:fixtureHash }
            Set-Content -LiteralPath $OutFile -Value "$hash  archive.zip"
        } else {
            Copy-Item -LiteralPath $script:fixtureZip -Destination $OutFile
        }
    }

    Test-Case 'dry run has no filesystem, environment, persistent, or download effects' {
        Reset-Mocks
        $script:failRead = $true
        $script:failWrite = $true
        $script:failDownload = $true
        $beforePath = $env:PATH
        $beforeFiles = @(Get-ChildItem -LiteralPath $root -Recurse).Count
        $target = Join-Path $root 'dry-run'
        $output = (Invoke-H5vInstall -Version 'v1.2.3' -InstallDir $target -DryRun 6>&1 | Out-String)
        Assert-Equal $env:PATH $beforePath 'Dry run changed process PATH'
        Assert-Equal (@(Get-ChildItem -LiteralPath $root -Recurse).Count) $beforeFiles 'Dry run wrote files'
        Assert-Equal $script:reads 0 'Dry run read User PATH'
        Assert-Equal $script:writes 0 'Dry run wrote User PATH'
        Assert-Equal $script:downloads 0 'Dry run downloaded files'
        Assert-True ($output.Contains('no files, environment variables, or registry values changed')) 'Dry-run report missing'
    }

    Test-Case 'successful install handles literal paths and reports shadowing without reordering' {
        Reset-Mocks
        $target = Join-Path $root "space [literal] O'Brien`$`` & tools"
        $script:resolvedCommand = [pscustomobject]@{
            CommandType = 'Alias'
            Definition = 'old-h5v'
        }
        $beforePath = $env:PATH
        $output = (Invoke-H5vInstall -Version '1.2.3' -InstallDir $target 6>&1 | Out-String)
        $binary = Join-Path $target 'h5v.exe'
        Assert-True (Test-Path -LiteralPath $binary) 'Binary not installed at literal path'
        Assert-Equal $script:userPath $target 'Wrong persistent install path'
        Assert-Equal $env:PATH ($beforePath + ';' + $target) 'Existing precedence changed'
        Assert-True ($output.Contains('shadowed by existing Alias: old-h5v')) 'Shadowing not reported'
        Assert-True ($output.Contains(('& ' + (ConvertTo-PowerShellLiteral $binary)))) 'Safe full-path invocation missing'
        Assert-True ($output.Contains('Parent processes and existing terminals')) 'Terminal limitations missing'
        Assert-True ($output.Contains('Manual activation')) 'Manual activation missing'
    }

    Test-Case 'installed binary survives optional persistent setup failures' {
        foreach ($failure in @('failRead', 'failWrite')) {
            Reset-Mocks
            Set-Variable -Name $failure -Scope Script -Value $true
            $target = Join-Path $root $failure
            $output = (Invoke-H5vInstall -Version '1.2.3' -InstallDir $target 3>&1 6>&1 | Out-String)
            Assert-True (Test-Path -LiteralPath (Join-Path $target 'h5v.exe')) 'Optional PATH failure lost binary'
            Assert-True ($output.Contains('Persistent PATH: FAILED:')) 'Persistent failure status missing'
            Assert-True ($output.Contains('Manual persistent recovery')) 'Recovery missing'
            Assert-True ($output.Contains('Current-process PATH: install directory present')) 'Separate process readiness missing'
        }
    }

    Test-Case 'full install opt-out and new-binary command report' {
        Reset-Mocks
        $target = Join-Path $root 'opt-out'
        $binary = Join-Path $target 'h5v.exe'
        $script:resolvedCommand = [pscustomobject]@{
            CommandType = 'Application'
            Path = $binary
        }
        $output = (Invoke-H5vInstall -Version '1.2.3' -InstallDir $target -NoModifyPath 6>&1 | Out-String)
        Assert-True (Test-Path -LiteralPath $binary) 'Opt-out prevented installation'
        Assert-Equal $script:reads 0 'Install opt-out read User PATH'
        Assert-Equal $script:writes 0 'Install opt-out wrote User PATH'
        Assert-True ($output.Contains('resolves to the newly installed binary')) 'New binary resolution missing'
    }

    Test-Case 'download and hash failures remain errors and never configure PATH' {
        foreach ($failure in @('failDownload', 'badHash')) {
            Reset-Mocks
            Set-Variable -Name $failure -Scope Script -Value $true
            $target = Join-Path $root $failure
            $threw = $false
            try {
                Invoke-H5vInstall -Version '1.2.3' -InstallDir $target
            } catch { $threw = $true }
            Assert-True $threw "$failure did not fail installation"
            Assert-True (-not (Test-Path -LiteralPath (Join-Path $target 'h5v.exe'))) 'Invalid download installed a binary'
            Assert-Equal $script:reads 0 'Failed installation configured PATH'
        }
    }

    Test-Case 'installation filesystem failures remain errors' {
        Reset-Mocks
        $target = Join-Path $root 'not-a-directory'
        Set-Content -LiteralPath $target -Value 'existing file'
        $threw = $false
        try {
            Invoke-H5vInstall -Version '1.2.3' -InstallDir $target
        } catch { $threw = $true }
        Assert-True $threw 'Filesystem failure was treated as success'
        Assert-Equal $script:reads 0 'Failed filesystem install configured PATH'
    }

    Test-Case 'missing archive binary makes copy fail without configuring PATH' {
        Reset-Mocks
        $savedZip = $script:fixtureZip
        $savedHash = $script:fixtureHash
        try {
            $emptyFixture = Join-Path $root 'empty-fixture'
            New-Item -ItemType Directory -Path (Join-Path $emptyFixture 'h5v-x86_64-pc-windows-msvc-v1.2.3') -Force | Out-Null
            $script:fixtureZip = Join-Path $root 'missing-binary.zip'
            [IO.Compression.ZipFile]::CreateFromDirectory($emptyFixture, $script:fixtureZip)
            $script:fixtureHash = (Get-FileHash -LiteralPath $script:fixtureZip -Algorithm SHA256).Hash
            $target = Join-Path $root 'missing-binary'
            $threw = $false
            try {
                Invoke-H5vInstall -Version '1.2.3' -InstallDir $target
            } catch { $threw = $true }
            Assert-True $threw 'Missing binary copy was treated as success'
            Assert-Equal $script:reads 0 'Failed copy configured PATH'
            Assert-True (-not (Test-Path -LiteralPath (Join-Path $target 'h5v.exe'))) 'Missing binary was installed'
        } finally {
            $script:fixtureZip = $savedZip
            $script:fixtureHash = $savedHash
        }
    }

    if ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT) {
        Test-Case 'Windows native command lookup detects a preexisting executable' {
            Reset-Mocks
            $oldDir = Join-Path $root 'old'
            New-Item -ItemType Directory -Path $oldDir | Out-Null
            $oldBinary = Join-Path $oldDir 'h5v.exe'
            Set-Content -LiteralPath $oldBinary -Value 'old binary'
            $env:PATH = "$oldDir;$env:PATH"
            $script:nativeResolution = $true
            $target = Join-Path $root 'native-shadow'
            $output = (Invoke-H5vInstall -Version '1.2.3' -InstallDir $target 6>&1 | Out-String)
            Assert-Equal (Get-Command h5v).Path $oldBinary 'Installer overrode preexisting executable'
            Assert-True ($output.Contains("shadowed by existing Application: $oldBinary")) 'Native shadowing not reported'
        }
        Test-Case 'Windows native command lookup detects the new executable' {
            Reset-Mocks
            $env:PATH = ''
            $script:nativeResolution = $true
            $target = Join-Path $root 'native-new'
            $output = (Invoke-H5vInstall -Version '1.2.3' -InstallDir $target -NoModifyPath 6>&1 | Out-String)
            Assert-Equal (Get-Command h5v).Path (Join-Path $target 'h5v.exe') 'New executable is not resolvable'
            Assert-True ($output.Contains('resolves to the newly installed binary')) 'Native new-binary report missing'
        }
    } else {
        Write-Host 'SKIP: Windows-native executable resolution tests (covered by Windows CI).'
    }

    Write-Host "Passed $script:passed installer tests."
} finally {
    $env:PATH = $originalProcessPath
    if (Test-Path -LiteralPath $root) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
