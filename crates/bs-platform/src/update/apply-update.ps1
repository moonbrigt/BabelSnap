param(
    [Parameter(Mandatory=$true)][int]$AppPid,
    [Parameter(Mandatory=$true)][string]$Executable,
    [Parameter(Mandatory=$true)][string]$FailureNotice,
    [switch]$Isolated,
    [string]$DataRoot
)

$ErrorActionPreference = 'Stop'

function Start-BabelSnap {
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = $Executable
    $start.WorkingDirectory = Split-Path -LiteralPath $Executable
    $start.UseShellExecute = $false
    if ($Isolated) { $start.Arguments = '--isolated' }
    if ($DataRoot) {
        $quoted = $DataRoot -replace '(\\+)$', '$1$1'
        $start.Arguments += ' --data-root "' + $quoted + '"'
    }
    [System.Diagnostics.Process]::Start($start).Dispose()
}

function Assert-PlainFile([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -ne $item -and ($item.PSIsContainer -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
        throw 'Invalid update destination'
    }
}

$target = Split-Path -LiteralPath $Executable
# The install directory can be shared by instances with different data roots.
$installLock = [IO.FileStream]::new(
    (Join-Path $target '.babelsnap-update.lock'), [IO.FileMode]::CreateNew,
    [IO.FileAccess]::ReadWrite, [IO.FileShare]::None, 4096, [IO.FileOptions]::DeleteOnClose)

$running = Get-Process -Id $AppPid
# Acquire the process handle before acknowledging the handoff so PID reuse is harmless.
$null = $running.Handle
[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'ready'), '')
try {
    if (!$running.WaitForExit(20000)) { exit 1 }
} finally {
    $running.Dispose()
}

$staged = Join-Path $PSScriptRoot 'staged'
$transaction = Join-Path $target ('.babelsnap-update-' + [guid]::NewGuid().ToString('N'))
$journal = New-Object 'System.Collections.Generic.List[object]'
$sources = @{}
$keepTransaction = $false
try {
    Import-Module (Join-Path $PSHOME 'Modules/Microsoft.PowerShell.Utility/Microsoft.PowerShell.Utility.psd1')
    $expected = New-Object 'System.Collections.Generic.Dictionary[string,string]'
    foreach ($line in $env:BABELSNAP_UPDATE_MANIFEST.TrimEnd() -split "`n") {
        $hash, $name = $line -split ' ', 2
        $expected.Add($name, $hash)
    }
    $files = @(Get-ChildItem -LiteralPath $staged -Force |
        Sort-Object { $_.Name -ieq [IO.Path]::GetFileName($Executable) }, Name)
    if ($files.Count -ne $expected.get_Count()) { throw 'Unexpected staged file set' }
    # Verify all files before changing the install. Copy from the same handles,
    # which deny writes and deletes even if an ancestor directory is replaced.
    foreach ($file in $files) {
        if (!$expected.ContainsKey($file.Name) -or $file.PSIsContainer -or
            ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected staged file'
        }
        $source = [IO.File]::OpenRead($file.FullName)
        $sources.Add($file.Name, $source)
        $hash = Microsoft.PowerShell.Utility\Get-FileHash -InputStream $source -Algorithm SHA256
        if ($hash.Hash -ne $expected[$file.Name]) {
            throw 'Staged file hash mismatch'
        }
        $source.Position = 0
    }
    $privateAcl = [IO.Directory]::GetAccessControl((Split-Path -LiteralPath $PSScriptRoot),
        [Security.AccessControl.AccessControlSections]::Access)
    $null = [IO.Directory]::CreateDirectory($transaction, $privateAcl)
    foreach ($file in $files) {
        $destination = Join-Path $target $file.Name
        $backup = Join-Path $transaction ($file.Name + '.bak')
        Assert-PlainFile $destination
        $entry = @{ Destination = $destination; Backup = $backup; Installed = $false }
        $journal.Add($entry)
        if ([IO.File]::Exists($destination)) { [IO.File]::Move($destination, $backup) }
        $output = [IO.File]::Open($destination, [IO.FileMode]::CreateNew,
            [IO.FileAccess]::Write, [IO.FileShare]::None)
        $entry.Installed = $true
        try { $sources[$file.Name].CopyTo($output) } finally { $output.Dispose() }
    }
    Start-BabelSnap
} catch {
    for ($i = $journal.Count - 1; $i -ge 0; $i--) {
        $entry = $journal[$i]
        try {
            if ($entry.Installed) { [IO.File]::Delete($entry.Destination) }
            if ([IO.File]::Exists($entry.Backup)) { [IO.File]::Move($entry.Backup, $entry.Destination) }
        } catch {
            $keepTransaction = $true
        }
    }
    try {
        [IO.File]::WriteAllText($FailureNotice, '')
    } finally {
        if (!$keepTransaction) { Start-BabelSnap }
    }
    exit 1
} finally {
    foreach ($source in $sources.get_Values()) { $source.Dispose() }
    if (!$keepTransaction) {
        Remove-Item -LiteralPath $transaction -Recurse -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $PSScriptRoot -Recurse -Force -ErrorAction SilentlyContinue
    $installLock.Dispose()
}
