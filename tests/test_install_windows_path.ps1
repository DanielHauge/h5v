# Execute install.sh's actual embedded PowerShell with in-memory registry I/O.
# Fail closed before execution: no native registry or Environment API may run.
$ErrorActionPreference = 'Stop'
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
    & $Body
    $script:passed++
    Write-Host "PASS: $Name"
}

function ConvertTo-MockedRegistryPayload([string]$Code) {
    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput($Code, [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw "Embedded PowerShell does not parse: $errors" }

    # No commands (including registry-provider cmdlets or dynamic invocation).
    $commands = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.CommandAst]
    }, $true))
    if ($commands.Count) { throw 'Unexpected command in registry payload; review test isolation before execution.' }

    $types = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.TypeExpressionAst] -or
        $node -is [System.Management.Automation.Language.TypeConstraintAst]
    }, $true))
    $boundaries = @()
    foreach ($type in $types) {
        $name = $type.TypeName.FullName
        if ($name -in @('Environment', 'System.Environment')) {
            throw 'Unsafe Environment API: raw User PATH text and registry kind must be preserved.'
        }
        if ($name -eq 'Microsoft.Win32.Registry') {
            $member = $type.Parent
            if ($member -isnot [System.Management.Automation.Language.MemberExpressionAst] -or
                -not $member.Static -or $member.Member.Value -cne 'CurrentUser') {
                throw 'Only the CurrentUser registry boundary can be mocked safely.'
            }
            $boundaries += $member
        } elseif ($name -notin @(
            'Microsoft.Win32.RegistryValueKind', 'Microsoft.Win32.RegistryValueOptions',
            'string', 'System.String', 'char', 'System.Char', 'char[]', 'System.Char[]',
            'StringComparison', 'System.StringComparison'
        )) {
            throw "Unexpected payload type '$name'; review test isolation before execution."
        }
    }
    if (-not $boundaries.Count) { throw 'No native registry boundary found in embedded payload.' }
    foreach ($boundary in ($boundaries | Sort-Object { $_.Extent.StartOffset } -Descending)) {
        # The only source transformation: replace the static native hive object.
        $Code = $Code.Remove($boundary.Extent.StartOffset, $boundary.Extent.EndOffset - $boundary.Extent.StartOffset).
            Insert($boundary.Extent.StartOffset, '($script:fakeHive)')
    }
    return [scriptblock]::Create($Code)
}

class FakePathStore {
    [bool]$HasValue = $true
    [object]$Value
    [Microsoft.Win32.RegistryValueKind]$Kind = [Microsoft.Win32.RegistryValueKind]::ExpandString
    [bool]$FailWrites
    [int]$Commits
    [System.Collections.Generic.List[object]]$Reads = [System.Collections.Generic.List[object]]::new()
    [System.Collections.Generic.List[object]]$KindReads = [System.Collections.Generic.List[object]]::new()
    [System.Collections.Generic.List[object]]$Writes = [System.Collections.Generic.List[object]]::new()
}

class FakePathKey {
    [FakePathStore]$Store
    [bool]$Writable
    [int]$Disposals

    FakePathKey([FakePathStore]$store, [bool]$writable) {
        $this.Store = $store
        $this.Writable = $writable
    }
    [void] Check([string]$name) {
        if ($this.Disposals) { throw 'Access after registry key disposal.' }
        if ($name -ine 'Path') { throw "Unexpected registry value: $name" }
    }
    [string[]] GetValueNames() {
        $this.Check('Path')
        if ($this.Store.HasValue) { return [string[]]@('pAtH') }
        return [string[]]@()
    }
    [object] GetValue([string]$name, [object]$defaultValue, [Microsoft.Win32.RegistryValueOptions]$options) {
        $this.Check($name)
        $this.Store.Reads.Add([pscustomobject]@{ Name = $name; Options = $options })
        if (-not $this.Store.HasValue) { return $defaultValue }
        return $this.Store.Value
    }
    [Microsoft.Win32.RegistryValueKind] GetValueKind([string]$name) {
        $this.Check($name)
        $this.Store.KindReads.Add($name)
        if (-not $this.Store.HasValue) { throw 'Registry value does not exist.' }
        return $this.Store.Kind
    }
    [void] SetValue([string]$name, [object]$value, [Microsoft.Win32.RegistryValueKind]$kind) {
        $this.Check($name)
        if (-not $this.Writable) { throw 'Attempt to write a read-only key.' }
        $this.Store.Writes.Add([pscustomobject]@{ Name = $name; Value = $value; Kind = $kind })
        if ($this.Store.FailWrites) { throw 'Simulated registry write failure.' }
        $this.Store.Value = $value
        $this.Store.Kind = $kind
        $this.Store.HasValue = $true
        $this.Store.Commits++
    }
    [void] Dispose() {
        $this.Disposals++
        if ($this.Disposals -gt 1) { throw 'Registry key disposed more than once.' }
    }
}

class FakePathHive {
    [FakePathStore]$Store
    [System.Collections.Generic.List[object]]$Keys = [System.Collections.Generic.List[object]]::new()

    FakePathHive([FakePathStore]$store) { $this.Store = $store }
    [FakePathKey] OpenSubKey([string]$name) { return $this.OpenSubKey($name, $false) }
    [FakePathKey] OpenSubKey([string]$name, [bool]$writable) {
        if ($name -cne 'Environment') { throw "Unexpected registry key: $name" }
        $key = [FakePathKey]::new($this.Store, $writable)
        $this.Keys.Add($key)
        return $key
    }
    [FakePathKey] CreateSubKey([string]$name) { return $this.OpenSubKey($name, $true) }
}

function Invoke-Payload([FakePathStore]$Store, [string]$Directory = 'C:\h5v\bin') {
    $savedDir = $env:H5V_NATIVE_INSTALL_DIR
    $savedProcessPath = $env:PATH
    $script:fakeHive = [FakePathHive]::new($Store)
    try {
        $env:H5V_NATIVE_INSTALL_DIR = $Directory
        & $script:payload
    } finally {
        $env:H5V_NATIVE_INSTALL_DIR = $savedDir
        $actualProcessPath = $env:PATH
        $env:PATH = $savedProcessPath
        Assert-Equal $actualProcessPath $savedProcessPath 'Payload changed inherited process PATH'
    }
}

function Assert-RegistryCalls([FakePathStore]$Store) {
    Assert-True ($script:fakeHive.Keys.Count -gt 0) 'Payload did not use the fake registry'
    foreach ($key in $script:fakeHive.Keys) {
        Assert-Equal $key.Disposals 1 'Registry key was not disposed exactly once'
    }
    foreach ($read in $Store.Reads) {
        Assert-Equal $read.Options ([Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames) 'Registry read could expand references'
        Assert-Equal $read.Name 'Path' 'Wrong registry value read'
    }
    foreach ($write in $Store.Writes) {
        Assert-Equal $write.Name 'Path' 'Wrong registry value written'
    }
}

Test-Case 'legacy Environment getters and setters are rejected before execution' {
    foreach ($code in @(
        '[Environment]::GetEnvironmentVariable("Path", "User")',
        '[System.Environment]::SetEnvironmentVariable("Path", "unsafe", "User")'
    )) {
        $rejected = $false
        try { $null = ConvertTo-MockedRegistryPayload $code } catch {
            Assert-True ($_.Exception.Message.Contains('Unsafe Environment API')) 'Unexpected legacy API rejection'
            $rejected = $true
        }
        Assert-True $rejected 'Legacy Environment API could execute'
    }
}

Test-Case 'unmockable registry access and commands fail closed' {
    foreach ($code in @(
        '[Microsoft.Win32.Registry]::GetValue("HKEY_CURRENT_USER\Environment", "Path", "")',
        '[Microsoft.Win32.RegistryKey]::OpenBaseKey(0, 0)',
        'Get-ItemProperty HKCU:\Environment',
        '& $untrustedCommand'
    )) {
        $rejected = $false
        try { $null = ConvertTo-MockedRegistryPayload $code } catch { $rejected = $true }
        Assert-True $rejected 'Unmocked native I/O could execute'
    }
}

$shellPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'install.sh'
$source = Get-Content -LiteralPath $shellPath -Raw
$matches = [regex]::Matches($source, '(?ms)^setup_windows_path\(\) \{.*?^\s*H5V_NATIVE_INSTALL_DIR=[^\r\n]* -Command ''(?<code>.*?)^'' \|\| return 1')
Assert-Equal $matches.Count 1 'Expected exactly one shell Windows PATH payload'
$code = $matches[0].Groups['code'].Value
Assert-True (-not $code.Contains("'")) 'Unsupported shell quoting in embedded payload'
$script:payload = ConvertTo-MockedRegistryPayload $code

Test-Case 'missing User PATH appends without inheriting process PATH' {
    $store = [FakePathStore]::new()
    $store.HasValue = $false
    Invoke-Payload $store
    Assert-Equal $store.Value 'C:\h5v\bin' 'Missing PATH was not initialized'
    Assert-Equal $store.Commits 1 'Expected one registry write'
    Assert-True ($store.Kind -in @([Microsoft.Win32.RegistryValueKind]::String, [Microsoft.Win32.RegistryValueKind]::ExpandString)) 'New PATH is not a string registry value'
    Assert-Equal $store.Reads.Count 1 'Expected a raw registry read'
    Assert-RegistryCalls $store
}

Test-Case 'empty, single, and multiple entries append exactly for both string kinds' {
    foreach ($kind in @([Microsoft.Win32.RegistryValueKind]::String, [Microsoft.Win32.RegistryValueKind]::ExpandString)) {
        foreach ($before in @('', 'C:\one', 'C:\one;C:\two')) {
            $store = [FakePathStore]::new()
            $store.Kind = $kind
            $store.Value = $before
            Invoke-Payload $store
            $expected = if ($before) { "$before;C:\h5v\bin" } else { 'C:\h5v\bin' }
            Assert-Equal $store.Value $expected 'PATH text corrupted during append'
            Assert-Equal $store.Kind $kind 'Existing registry kind changed'
            Assert-Equal $store.Writes[0].Kind $kind 'SetValue did not receive the actual original kind'
            Assert-Equal $store.KindReads.Count 1 'Original registry kind was not read'
            Assert-Equal $store.Reads.Count 1 'Original PATH was not read'
            Assert-Equal $store.Commits 1 'Expected one commit'
            Assert-RegistryCalls $store
        }
    }
}

Test-Case 'raw references and empty entries survive for REG_EXPAND_SZ and REG_SZ' {
    foreach ($kind in @([Microsoft.Win32.RegistryValueKind]::String, [Microsoft.Win32.RegistryValueKind]::ExpandString)) {
        foreach ($before in @('%LOCALAPPDATA%\Tools;C:\one', ';%LOCALAPPDATA%\Tools;;C:\Mixed Case\;')) {
            $store = [FakePathStore]::new()
            $store.Kind = $kind
            $store.Value = $before
            Invoke-Payload $store
            $separator = if ($before.EndsWith(';')) { '' } else { ';' }
            Assert-Equal $store.Value ($before + $separator + 'C:\h5v\bin') 'Raw references or empty entries changed'
            Assert-Equal $store.Kind $kind 'Reference registry kind changed'
            Assert-Equal $store.Writes[0].Kind $kind 'SetValue kind did not preserve reference semantics'
            Assert-Equal $store.Reads.Count 1 'Raw reference value was not read'
            Assert-RegistryCalls $store
        }
    }
}

Test-Case 'case-insensitive and trailing-separator duplicates never write' {
    foreach ($before in @('c:\H5V\BIN\', 'C:\h5v\bin/', 'C:\one;c:\H5V\bin\\;C:\two')) {
        $store = [FakePathStore]::new()
        $store.Value = $before
        Invoke-Payload $store
        Assert-Equal $store.Value $before 'Duplicate changed original PATH'
        Assert-Equal $store.Writes.Count 0 'Duplicate caused a registry write'
        Assert-RegistryCalls $store
    }
}

Test-Case 'non-string registry kinds are refused without changing existing values' {
    foreach ($kind in @([Microsoft.Win32.RegistryValueKind]::MultiString, [Microsoft.Win32.RegistryValueKind]::DWord, [Microsoft.Win32.RegistryValueKind]::Binary)) {
        $store = [FakePathStore]::new()
        $store.Kind = $kind
        $store.Value = 'C:\original'
        $threw = $false
        try { Invoke-Payload $store } catch { $threw = $true }
        Assert-True $threw 'Non-string registry kind was accepted'
        Assert-Equal $store.Value 'C:\original' 'Invalid kind lost original value'
        Assert-Equal $store.Kind $kind 'Invalid kind was changed'
        Assert-Equal $store.Writes.Count 0 'Invalid kind reached SetValue'
        Assert-RegistryCalls $store
    }
}

Test-Case 'non-string values and present null values are refused' {
    foreach ($value in @($null, 42, [string[]]@('C:\one', 'C:\two'))) {
        $store = [FakePathStore]::new()
        $store.Value = $value
        $threw = $false
        try { Invoke-Payload $store } catch { $threw = $true }
        Assert-True $threw 'Non-string value was accepted'
        Assert-True ([object]::Equals($store.Value, $value)) 'Invalid value was changed'
        Assert-Equal $store.Writes.Count 0 'Invalid value reached SetValue'
        Assert-RegistryCalls $store
    }
}

Test-Case 'failed writes preserve original raw value and kind and dispose the key' {
    foreach ($kind in @([Microsoft.Win32.RegistryValueKind]::String, [Microsoft.Win32.RegistryValueKind]::ExpandString)) {
        $store = [FakePathStore]::new()
        $store.Value = '%LOCALAPPDATA%\Tools;;C:\original;'
        $store.Kind = $kind
        $store.FailWrites = $true
        $threw = $false
        try { Invoke-Payload $store } catch {
            Assert-True ($_.Exception.Message.Contains('Simulated registry write failure')) 'Unexpected write failure'
            $threw = $true
        }
        Assert-True $threw 'Failed write was treated as success'
        Assert-Equal $store.Value '%LOCALAPPDATA%\Tools;;C:\original;' 'Failed write lost original text'
        Assert-Equal $store.Kind $kind 'Failed write changed original kind'
        Assert-Equal $store.Commits 0 'Failed write committed data'
        Assert-Equal $store.Writes.Count 1 'Expected one attempted SetValue'
        Assert-Equal $store.Writes[0].Kind $kind 'Failed SetValue received wrong registry kind'
        Assert-RegistryCalls $store
    }
}

Write-Host "Passed $script:passed embedded Windows PATH tests (mock registry; no native registry access)."
