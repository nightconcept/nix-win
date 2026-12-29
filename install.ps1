<#
.SYNOPSIS
    Sets up a PC from a nix-win flake, or updates win-rebuild.

.DESCRIPTION
    Installs PowerShell 7, Git, the Visual C++ runtime and Scoop, clones the repo of your flake, runs its key
    setup and installs win-rebuild. Then it lists what a switch would change, and switches only after you say yes.

    It skips what is there already. If it stops, fix what it names and run the same command again.
    Take this file from a release of nix-win: that one names its win-rebuild.exe and the hash it must have.

.PARAMETER Flake
    The address of the Git repo with your flake. Not needed when Folder has the flake already.

.PARAMETER Folder
    Where the repo is or goes. By default a folder with the repo's name in your profile.

.PARAMETER HostName
    The name of this PC below windowsConfigurations. By default the name of the computer, in capitals or not.

.PARAMETER KeySetup
    A PowerShell script in the repo that sets up your keys, such as scripts\keys.ps1. It runs once.

.PARAMETER Update
    Only installs or updates win-rebuild.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -Flake https://example.com/me/dotfiles -HostName desk

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -Update
#>
param(
    [string]$Flake,
    [string]$Folder,
    [string]$HostName,
    [string]$KeySetup,
    [switch]$Update
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# With $true, a program that fails would end the script before its message for that step.
$PSNativeCommandUseErrorActionPreference = $false

# `just release-build` writes these two in the copy that belongs to a release.
$WinRebuildVersion = ''
$WinRebuildSha256 = ''
$ReleasePage = 'https://forge.solivan.dev/nightconcept/nix-win/releases'

# Scoop's own installer, at a commit of github.com/ScoopInstaller/Install.
$ScoopInstallerUrl = 'https://raw.githubusercontent.com/ScoopInstaller/Install/e983215f03f87e63e341337fe106fb5fc9c35bd1/install.ps1'
$ScoopInstallerSha256 = '4d2e09ddc6deba5268dc8125f5234c16327cc3f39b104172e91fe3838ac9c639'

$ProgramFolder = Join-Path $env:LOCALAPPDATA 'Programs\nix-win'
$SetupFolder = Join-Path $ProgramFolder 'setup'
# A run that is killed leaves files here, which the next one must not take for its own.
$Staging = Join-Path $SetupFolder "run-$([guid]::NewGuid().ToString('N'))"
$UserEnvironment = 'HKCU:\Environment'
$MachineEnvironment = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
$VcRuntime = 'HKLM:\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64'
$ExitCode = 0

function Write-Step([string]$Text) {
    Write-Host "==> $Text" -ForegroundColor Cyan
}

function Test-Administrator {
    $me = New-Object Security.Principal.WindowsPrincipal ([Security.Principal.WindowsIdentity]::GetCurrent())
    $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Find-Program([string]$Name) {
    Get-Command $Name -CommandType Application -ErrorAction Ignore |
        Select-Object -First 1 -ExpandProperty Source
}

function Resolve-Folder([string]$Path) {
    $whole = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    $trimmed = $whole.TrimEnd('\', '/')
    if ($trimmed.EndsWith(':')) { "$trimmed\" } else { $trimmed }
}

function Test-MissingOrEmpty([string]$Path) {
    -not (Test-Path -LiteralPath $Path) -or -not (Get-ChildItem -LiteralPath $Path -Force | Select-Object -First 1)
}

# Windows PowerShell and PowerShell 7 each write another encoding by default.
function Write-Note([string]$File, [string[]]$Lines) {
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($File))
    [IO.File]::WriteAllLines($File, $Lines)
}

function Read-Note([string]$File) {
    if (Test-Path -LiteralPath $File) { [IO.File]::ReadAllLines($File) }
}

function Read-SavedPath([string]$Key, [switch]$AsWritten) {
    $options = if ($AsWritten) { 'DoNotExpandEnvironmentNames' } else { 'None' }
    $found = Get-Item $Key -ErrorAction Ignore
    if ($found) { [string]$found.GetValue('Path', '', $options) }
}

# An installer writes the Path to the registry, where a running terminal doesn't see it.
function Update-ProcessPath {
    $here = $env:Path -split ';'
    $saved = @($MachineEnvironment, $UserEnvironment) | ForEach-Object { (Read-SavedPath $_) -split ';' }
    $new = @($saved | Where-Object { $_ -and $here -notcontains $_ } | Select-Object -Unique)
    if ($new) { $env:Path = (@($env:Path.TrimEnd(';')) + $new) -join ';' }
}

# Removing a variable that isn't there tells the other programs to read the variables again.
function Send-EnvironmentChange {
    [Environment]::SetEnvironmentVariable('NIX_WIN_NO_SUCH_VARIABLE', $null, 'User')
}

function Add-ToUserPath([string]$Entry) {
    if (((Read-SavedPath $UserEnvironment) -split ';') -notcontains $Entry) {
        # As it is written, or a %variable% in it would be lost.
        $old = [string](Read-SavedPath $UserEnvironment -AsWritten)
        $new = (@($old.TrimEnd(';')) + $Entry | Where-Object { $_ }) -join ';'
        # In a value of another kind, a %variable% is only text.
        $key = Get-Item $UserEnvironment
        $kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { 'ExpandString' }
        Set-ItemProperty $UserEnvironment -Name Path -Value $new -Type $kind
        Send-EnvironmentChange
    }
    Update-ProcessPath
}

function Get-Sha256([string]$File) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($File)
    try { -join ($sha.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') }) }
    finally { $stream.Dispose() }
}

function Assert-Sha256([string]$File, [string]$Sha256, [string]$What) {
    $found = Get-Sha256 $File
    if ($found -ne $Sha256) {
        Remove-Item -LiteralPath $File
        throw "$What isn't the expected file, so it was deleted.`n  wanted: $Sha256`n  got:    $found"
    }
}

function Save-Download([string]$Url, [string]$Sha256, [string]$File) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 'Tls12'
    try {
        # Invoke-WebRequest of Windows PowerShell is many times slower.
        (New-Object Net.WebClient).DownloadFile($Url, $File)
    } catch {
        throw "The download of $Url failed: $($_.Exception.GetBaseException().Message)`nCheck the network."
    }
    Assert-Sha256 $File $Sha256 "The download of $Url"
}

# Windows closes the file when this run ends, however it ends.
function Open-Lock([string]$Name, [IO.FileShare]$Share, [string]$Busy) {
    try { [IO.File]::Open((Join-Path $SetupFolder $Name), 'OpenOrCreate', 'ReadWrite', $Share) }
    catch {
        $why = $_.Exception.GetBaseException()
        # ERROR_SHARING_VIOLATION
        if ($why.HResult -ne -2147024864) { throw $why }
        throw $Busy
    }
}

function Enter-Turn {
    $null = [IO.Directory]::CreateDirectory($SetupFolder)
    Open-Lock 'lock' 'None' 'Another install.ps1 of yours is at work. Wait until it is done.'
    foreach ($left in Get-ChildItem -LiteralPath $SetupFolder -Filter 'child-*.lock') {
        (Open-Lock $left.Name 'None' ("Scoop's installer or git, started by an install.ps1 that was stopped, is still at work.`n" +
            'Wait until it is done, or end its pwsh.exe or git.exe in the Task Manager.')).Dispose()
        Remove-Item -LiteralPath $left.FullName
    }
}

# What this starts inherits the open file. When this run is killed, the file stays, and is locked until the last of it ends.
function Invoke-Locked([scriptblock]$Start) {
    $name = "child-$([guid]::NewGuid().ToString('N')).lock"
    $lock = Open-Lock $name 'Delete, Inheritable'
    try { & $Start } finally { $lock.Dispose() }
    # The work is done. A helper that it left running can still have the file open, but locks nobody out any more.
    [IO.File]::Delete((Join-Path $SetupFolder $name))
}

function Install-WithWinget([string]$Name, [string]$Id, [scriptblock]$IsHere) {
    if (& $IsHere) { return Write-Step "$Name is here already" }
    $winget = Find-Program winget
    if (-not $winget) {
        throw "winget isn't here, so $Name can't be installed.`nInstall or update App Installer from the Microsoft Store."
    }
    Write-Step "Installing $Name. Windows may ask for permission"
    & $winget install --id $Id --exact --source winget --accept-package-agreements --accept-source-agreements --disable-interactivity
    $code = $LASTEXITCODE
    Update-ProcessPath
    if (-not (& $IsHere)) {
        throw ("winget didn't install $Name (exit code $code). Its own message is above.`n" +
            "If it asks for a restart, restart Windows. If it can't read its sources or doesn't know an option,`n" +
            "update App Installer in the Microsoft Store. To try it by hand: winget install --id $Id --exact")
    }
}

function Test-VcRuntime {
    $found = Get-ItemProperty $VcRuntime -ErrorAction Ignore
    [bool]($found -and $found.PSObject.Properties['Installed'] -and $found.Installed -eq 1)
}

function Get-ScoopConfigFile {
    $configs = if ($env:XDG_CONFIG_HOME) { $env:XDG_CONFIG_HOME } else { Join-Path $env:USERPROFILE '.config' }
    Join-Path $configs 'scoop\config.json'
}

function Read-ScoopConfig {
    $file = Get-ScoopConfigFile
    if (-not (Test-Path -LiteralPath $file)) { return New-Object PSObject }
    # The error of the parser is left out: it can quote the file, which may hold a token.
    $config = try { [IO.File]::ReadAllText($file) | ConvertFrom-Json } catch { $null }
    if ($config -isnot [Management.Automation.PSCustomObject]) { throw "Scoop's settings in $file aren't valid JSON.`nRepair that file." }
    $config
}

function Get-RootPath($ScoopConfig) {
    $root = $ScoopConfig.PSObject.Properties['root_path']
    if ($root -and $root.Value -is [string]) { $root.Value }
}

function Get-DefaultScoopRoot { Resolve-Folder (Join-Path $env:USERPROFILE 'scoop') }

# In the order of win-rebuild, `Setup::locate` in crates/nix-win-packages/src/scoop/mod.rs.
function Find-ScoopRoot {
    if ($env:SCOOP) { return Resolve-Folder $env:SCOOP }
    $root = Get-RootPath (Read-ScoopConfig)
    if ($root) { Resolve-Folder $root } else { Get-DefaultScoopRoot }
}

# Why this folder has no Scoop to use and can't get one. Nothing tells whose files are in it, so it stays as it is.
function Get-ScoopObstacle([string]$Root) {
    if (Test-MissingOrEmpty $Root) { return }
    # Scoop's installer writes the shims after its downloads, in this order.
    $missing = @('apps\scoop\current\bin\scoop.ps1', 'shims\scoop.ps1', 'shims\scoop.cmd' | Where-Object {
            # One that was stopped while it was written is there, but empty.
            $file = [IO.FileInfo](Join-Path $Root $_)
            -not $file.Exists -or -not $file.Length
        })
    if ($missing) {
        "$Root has files in it but no complete Scoop. Missing: $($missing -join ', ').`n" +
            "Look for files of yours in it, also in its folder persist, where Scoop keeps the data of your apps. Then rename $Root."
    }
}

# What Scoop's installer does last, so one that was stopped can have left it out.
function Register-Scoop([string]$Root) {
    Add-ToUserPath (Join-Path $Root 'shims')
    if ($Root -eq (Get-DefaultScoopRoot)) { return }
    foreach ($key in $UserEnvironment, $MachineEnvironment) {
        if ((Get-Item $key).GetValue('SCOOP')) { return }
    }
    $config = Read-ScoopConfig
    if (Get-RootPath $config) { return }
    $config | Add-Member -NotePropertyName root_path -NotePropertyValue $Root -Force
    # A stop while the file itself is written would lose the user's settings.
    $file = Get-ScoopConfigFile
    $new = "$file.nix-win-new"
    Write-Note $new (ConvertTo-Json $config -Depth 20)
    if (Test-Path -LiteralPath $file) { [IO.File]::Replace($new, $file, [NullString]::Value) } else { [IO.File]::Move($new, $file) }
}

function Install-Scoop {
    $root = Find-ScoopRoot
    $obstacle = Get-ScoopObstacle $root
    if ($obstacle) { throw $obstacle }
    if (-not (Test-MissingOrEmpty $root)) {
        Register-Scoop $root
        return Write-Step "Scoop is here already, in $root"
    }
    $other = Get-Command scoop -ErrorAction Ignore | Select-Object -First 1
    if ($other) {
        throw "There is a scoop command, $($other.Source), but no Scoop in $root.`nSet the variable SCOOP to the folder of your Scoop."
    }
    Write-Step "Installing Scoop in $root"
    $installer = Join-Path $Staging 'scoop-installer.ps1'
    Save-Download $ScoopInstallerUrl $ScoopInstallerSha256 $installer
    Invoke-Locked { & (Find-Program pwsh) -NoProfile -ExecutionPolicy Bypass -File $installer -ScoopDir $root }
    $code = $LASTEXITCODE
    $obstacle = Get-ScoopObstacle $root
    if ($code -or $obstacle -or (Test-MissingOrEmpty $root)) {
        throw "Scoop's installer failed (exit code $code). Its own message is above.`n$obstacle".TrimEnd()
    }
    Register-Scoop $root
}

function Get-Flake {
    if (Test-Path -LiteralPath (Join-Path $Folder 'flake.nix')) {
        return Write-Step "The flake is here already, in $Folder. It stays as it is; update it with git pull"
    }
    if (-not (Test-MissingOrEmpty $Folder)) {
        throw "$Folder has files in it but no flake.nix.`nMove it away, or name another folder with -Folder."
    }
    Write-Step "Cloning $Flake to $Folder"
    # A clone that is stopped leaves its folder, so this one gets its name only at the end.
    $partial = "$Folder.nix-win-partial-$([guid]::NewGuid().ToString('N'))"
    $null = [IO.Directory]::CreateDirectory($partial)
    try {
        # Git for Windows would change the line ends, and with them the files that the config makes.
        Invoke-Locked { & (Find-Program git) clone --config core.autocrlf=false -- $Flake $partial }
        if ($LASTEXITCODE) {
            throw "Git couldn't clone the repo. Its own message is above.`nCheck the address and that you may read it."
        }
        if (-not (Test-Path -LiteralPath (Join-Path $partial 'flake.nix'))) { throw "The repo at $Flake has no flake.nix at its top." }
        if (Test-Path -LiteralPath $Folder) { [IO.Directory]::Delete($Folder) }
        [IO.Directory]::Move($partial, $Folder)
    } finally {
        if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial -Recurse -Force -ErrorAction Ignore }
    }
}

function Invoke-KeySetup {
    $script = Join-Path $Folder $KeySetup
    if (-not (Test-Path -LiteralPath $script -PathType Leaf)) { throw "There is no $script.`nGive the path below the repo with -KeySetup." }
    $done = Join-Path $SetupFolder 'keys-done.txt'
    if ((Read-Note $done) -eq $script) {
        return Write-Step "The key setup ran already. To repeat it: pwsh -File `"$script`""
    }
    Write-Step "Running the key setup, $script"
    # Git brings a gpg, which a key setup may need. The git in the Path can be a shim in another folder.
    $tools = [IO.Path]::GetFullPath("$(& (Find-Program git) --exec-path)\..\..\..\usr\bin")
    $path = $env:Path
    $env:Path = "$path;$tools"
    try {
        if (-not (Find-Program gpg)) { Write-Step 'There is no gpg on this PC, and this Git brings none. Install one if your key setup needs it' }
        & (Find-Program pwsh) -NoProfile -ExecutionPolicy Bypass -File $script
    } finally { $env:Path = $path }
    if ($LASTEXITCODE) { throw "The key setup failed (exit code $LASTEXITCODE). Its own message is above." }
    Write-Note $done $script
}

function Get-ProductVersion([string]$File) {
    $version = $null
    if ([version]::TryParse((Get-Item -LiteralPath $File).VersionInfo.ProductVersion, [ref]$version)) { $version }
}

function Find-RunningWinRebuild([string]$Program) {
    foreach ($try in 1..10) {
        $all = @(Get-Process win-rebuild -ErrorAction Ignore)
        $same = @($all | Where-Object Path -EQ $Program)
        if ($same) { return $same[0] }
        # Windows hides the path of an administrator's process, and for a moment that of one that starts or ends.
        $hidden = @($all | Where-Object { -not $_.Path })
        if (-not $hidden) { return }
        Start-Sleep -Milliseconds 300
    }
    $hidden[0]
}

function Find-NewerWinRebuild {
    $program = Join-Path $ProgramFolder 'win-rebuild.exe'
    if (-not (Test-Path -LiteralPath $program) -or (Get-Sha256 $program) -eq $WinRebuildSha256) { return }
    $installed = Get-ProductVersion $program
    if ($installed -and $installed -gt [version]$WinRebuildVersion) { $installed }
}

# Only the file itself says that it is newer, so a setup doesn't start it.
function Assert-NoNewerWinRebuild {
    $newer = Find-NewerWinRebuild
    if ($newer) {
        throw ("$ProgramFolder\win-rebuild.exe says it is version $newer, and this install.ps1 can only check $WinRebuildVersion.`n" +
            "Take install.ps1 of the release v$newer, $ReleasePage.`nIf there is none, keep a copy of that file in another folder and delete it.")
    }
}

function Install-WinRebuild {
    $program = Join-Path $ProgramFolder 'win-rebuild.exe'
    if ((Test-Path -LiteralPath $program) -and (Get-Sha256 $program) -eq $WinRebuildSha256) {
        Add-ToUserPath $ProgramFolder
        return Write-Step "win-rebuild $WinRebuildVersion is here already"
    }
    # The key setup of the user ran since the first look.
    if (-not $Update) { Assert-NoNewerWinRebuild }
    $newer = Find-NewerWinRebuild
    if ($newer) {
        Add-ToUserPath $ProgramFolder
        return Write-Step "win-rebuild says it is version $newer, which is newer than $WinRebuildVersion. It stays"
    }
    Write-Step "Installing win-rebuild $WinRebuildVersion in $ProgramFolder"
    $new = Join-Path $Staging 'win-rebuild.exe'
    $beside = Join-Path $PSScriptRoot 'win-rebuild.exe'
    if ((Test-Path -LiteralPath $beside) -and (Get-Sha256 $beside) -eq $WinRebuildSha256) {
        Copy-Item -LiteralPath $beside $new
    } else {
        Save-Download "$ReleasePage/download/v$WinRebuildVersion/win-rebuild.exe" $WinRebuildSha256 $new
    }
    # A switch starts this file once more for its administrator's step, so it has to be the same until the end.
    $running = Find-RunningWinRebuild $program
    if ($running) { throw "win-rebuild is running (process $($running.Id)), so it can't be replaced.`nWait until it is done." }
    Assert-Sha256 $new $WinRebuildSha256 'The new win-rebuild.exe'
    try {
        if (Test-Path -LiteralPath $program) { [IO.File]::Replace($new, $program, [NullString]::Value) }
        else { [IO.File]::Move($new, $program) }
    } catch {
        throw "$program can't be replaced: $($_.Exception.GetBaseException().Message)`nClose what uses it."
    }
    Add-ToUserPath $ProgramFolder
}

function Invoke-Switch {
    $program = Join-Path $ProgramFolder 'win-rebuild.exe'
    # Without a name, win-rebuild takes the computer's and doesn't mind capitals.
    $config = if ($HostName) { "$Folder#$HostName" } else { $Folder }
    Write-Step "Listing what a switch to $config would change. The first time takes some minutes"
    & $program dry-activate --flake $config
    if ($LASTEXITCODE) {
        throw "win-rebuild couldn't list the changes. Its own message is above.`nNothing of the config was applied."
    }
    Write-Host ''
    $answer = Read-Host 'Make these changes now? Type yes to go on'
    if ($answer -notin 'y', 'yes') {
        return Write-Step "Nothing of the config was applied. When you are ready: win-rebuild switch --flake `"$config`""
    }
    & $program switch --flake $config
    if ($LASTEXITCODE) {
        $script:ExitCode = 1
        return Write-Step 'The switch did not do everything. win-rebuild says above what is left and how to go on'
    }
    Write-Step 'Done. Open a new terminal to use the new programs and variables'
}

# An SSH address needs its user name, such as git@, which is no secret.
function Assert-NoSecret([string]$Address) {
    if ($Address -match '^[a-z]:[\\/]|^\\\\|^/[^/]|^\.' -and $Address -notmatch '://') { return }
    $isPlain = if ($Address -match '://') {
        $Address -match '^(ssh://[^/\\:@?#%]+@|[a-z][a-z0-9+.-]*://)(\[[0-9a-f:.]+\]|[^/\\:@?#%]*)(:\d*)?(/[^?#]*)?$'
    } else {
        $Address -match '^([^/\\:@?#]+@)?[^@?#]*(/[^?#]*)?$' -and $Address -notmatch '^/|^[^/\\@]*:[^@]*@'
    }
    if (-not $isPlain) {
        throw ("The address of the flake has a login, a ? or a # in it. It isn't shown here, since that can be a secret,`n" +
            'and Git would write it down in the clone. Give the plain address: Git asks for a login.')
    }
}

function Resolve-Arguments {
    Assert-NoSecret $Flake
    if (-not $Folder) {
        if ($Flake -notmatch '([^/\\:]+?)(\.git)?[/\\]*$') { throw 'Name the address of your flake with -Flake, or use -Update.' }
        $script:Folder = Join-Path $env:USERPROFILE $Matches[1]
    }
    # Windows PowerShell makes a quote of the last backslash in "C:\my folder\".
    if ($Folder -match '["#]') { throw 'The folder has a " or a # in it. Write it without a backslash at its end, or name another one.' }
    $script:Folder = Resolve-Folder $Folder
    if (Test-Path -LiteralPath (Join-Path $Folder 'flake.nix')) { return }
    if (-not $Flake) { throw "$Folder has no flake.nix.`nName the address of your flake with -Flake." }
    if ($Folder.EndsWith('\')) { throw "$Folder is a whole drive.`nName a folder on it with -Folder." }
}

function Invoke-Setup {
    if (Test-Administrator) {
        throw "This is an administrator's window, and Scoop and your settings belong to you, not to the administrator.`nOpen a normal one. Windows asks for permission where it is needed."
    }
    if (-not $WinRebuildSha256) {
        throw "This install.ps1 is from the source of nix-win and names no win-rebuild.`nTake the one of a release: $ReleasePage"
    }
    if (-not $Update) { Resolve-Arguments }
    $turn = Enter-Turn
    try {
        # What a run left that was killed. No other one is at work.
        Get-ChildItem -LiteralPath $SetupFolder -Filter 'run-*' -Directory | Remove-Item -Recurse -Force -ErrorAction Ignore
        $null = [IO.Directory]::CreateDirectory($Staging)
        if ($Update) {
            Install-WinRebuild
            return Write-Step 'Done. Open a new terminal if this one does not find win-rebuild'
        }
        Assert-NoNewerWinRebuild
        Update-ProcessPath
        Install-WithWinget 'PowerShell 7' 'Microsoft.PowerShell' { Find-Program pwsh }
        Install-WithWinget 'Git' 'Git.Git' { Find-Program git }
        Install-WithWinget 'the Visual C++ runtime' 'Microsoft.VCRedist.2015+.x64' { Test-VcRuntime }
        Install-Scoop
        Get-Flake
        if ($KeySetup) { Invoke-KeySetup }
        Install-WinRebuild
        Invoke-Switch
    } finally {
        Remove-Item -LiteralPath $Staging -Recurse -Force -ErrorAction Ignore
        $turn.Dispose()
    }
}

function Start-Setup {
    try { Invoke-Setup }
    catch {
        $script:ExitCode = 1
        Write-Host "`nStopped: $($_.Exception.GetBaseException().Message)" -ForegroundColor Red
        Write-Host 'Then run the same command again. It skips what is done.'
    }
}

# A test loads the functions with `.` and starts them itself.
if ($MyInvocation.InvocationName -ne '.') {
    Start-Setup
    exit $ExitCode
}
