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
    The name of this PC below windowsConfigurations. By default the name of the computer.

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
    [string]$HostName = $env:COMPUTERNAME,
    [string]$KeySetup,
    [switch]$Update
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# Every exit code is looked at below, whatever a profile sets.
$PSNativeCommandUseErrorActionPreference = $false

# `just release-build` writes these two in the copy that belongs to a release.
$WinRebuildVersion = ''
$WinRebuildSha256 = ''
$ReleasePage = 'https://forge.solivan.dev/nightconcept/nix-win/releases'

# Scoop's own installer, at a commit of github.com/ScoopInstaller/Install.
$ScoopInstallerUrl = 'https://raw.githubusercontent.com/ScoopInstaller/Install/e983215f03f87e63e341337fe106fb5fc9c35bd1/install.ps1'
$ScoopInstallerSha256 = '4d2e09ddc6deba5268dc8125f5234c16327cc3f39b104172e91fe3838ac9c639'

$ProgramFolder = Join-Path $env:LOCALAPPDATA 'Programs\nix-win'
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
        Set-ItemProperty $UserEnvironment -Name Path -Value $new -Type ExpandString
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

# Puts a download at $File only when it has the hash.
function Save-Download([string]$Url, [string]$Sha256, [string]$File) {
    $null = New-Item -ItemType Directory -Force (Split-Path $File)
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 'Tls12'
    try {
        # Invoke-WebRequest of Windows PowerShell is many times slower.
        (New-Object Net.WebClient).DownloadFile($Url, "$File.partial")
    } catch {
        Remove-Item "$File.partial" -ErrorAction Ignore
        throw "The download of $Url failed: $($_.Exception.GetBaseException().Message)`nCheck the network."
    }
    $found = Get-Sha256 "$File.partial"
    if ($found -ne $Sha256) {
        Remove-Item "$File.partial"
        throw "The download of $Url isn't the expected file, so it was deleted.`n  wanted: $Sha256`n  got:    $found"
    }
    Move-Item "$File.partial" $File -Force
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
        throw "winget didn't install $Name (exit code $code). Its own message is above.`nTo try it by hand: winget install --id $Id --exact"
    }
}

function Test-VcRuntime {
    $found = Get-ItemProperty $VcRuntime -ErrorAction Ignore
    [bool]($found -and $found.PSObject.Properties['Installed'] -and $found.Installed -eq 1)
}

function Install-Scoop {
    $root = if ($env:SCOOP) { $env:SCOOP } else { Join-Path $env:USERPROFILE 'scoop' }
    # Is there from the start of the installation to its end.
    $unfinished = Join-Path $ProgramFolder 'setup\scoop-unfinished.txt'
    if (Test-Path $unfinished) {
        if (Test-Path $root) {
            # Scoop's installer refuses a folder with something in it.
            $aside = "$root.unfinished-$(Get-Date -Format yyyyMMdd-HHmmss)"
            Write-Step "The last installation of Scoop didn't finish. Moving what it left to $aside"
            Move-Item $root $aside
        }
        Remove-Item $unfinished
    }
    if (Test-Path (Join-Path $root 'apps\scoop\current\bin\scoop.ps1')) { return Write-Step 'Scoop is here already' }
    if ((Test-Path $root) -and (Get-ChildItem $root -Force | Select-Object -First 1)) {
        throw "$root has files in it but no Scoop, and Scoop only installs into an empty folder.`nMove that folder away."
    }
    Write-Step "Installing Scoop in $root"
    $installer = Join-Path $ProgramFolder 'setup\scoop-installer.ps1'
    Save-Download $ScoopInstallerUrl $ScoopInstallerSha256 $installer
    Set-Content $unfinished $root
    & (Find-Program pwsh) -NoProfile -ExecutionPolicy Bypass -File $installer -ScoopDir $root
    $code = $LASTEXITCODE
    if ($code -or -not (Test-Path (Join-Path $root 'apps\scoop\current\bin\scoop.ps1'))) {
        throw "Scoop's installer failed (exit code $code). Its own message is above."
    }
    Remove-Item $unfinished
    Update-ProcessPath
}

function Get-Flake {
    if (Test-Path (Join-Path $Folder 'flake.nix')) {
        return Write-Step "The flake is here already, in $Folder. It stays as it is; update it with git pull"
    }
    if ((Test-Path $Folder) -and (Get-ChildItem $Folder -Force | Select-Object -First 1)) {
        throw "$Folder has files in it but no flake.nix.`nMove it away, or name another folder with -Folder."
    }
    Write-Step "Cloning $Flake to $Folder"
    # A clone that is stopped leaves its folder, so this one gets its name only at the end.
    $partial = "$Folder.nix-win-partial"
    if (Test-Path $partial) { Remove-Item $partial -Recurse -Force }
    $null = New-Item -ItemType Directory -Force (Split-Path $Folder)
    # Git for Windows would change the line ends, and with them the files that the config makes.
    & (Find-Program git) clone --config core.autocrlf=false -- $Flake $partial
    if ($LASTEXITCODE) {
        throw "Git couldn't clone the repo. Its own message is above.`nCheck the address and that you may read it."
    }
    if (-not (Test-Path (Join-Path $partial 'flake.nix'))) { throw "The repo at $Flake has no flake.nix at its top." }
    if (Test-Path $Folder) { [IO.Directory]::Delete($Folder) }
    Move-Item $partial $Folder
}

function Invoke-KeySetup {
    $script = Join-Path $Folder $KeySetup
    if (-not (Test-Path $script -PathType Leaf)) { throw "There is no $script.`nGive the path below the repo with -KeySetup." }
    $done = Join-Path $ProgramFolder 'setup\keys-done.txt'
    if ((Get-Content $done -ErrorAction Ignore) -eq $script) {
        return Write-Step "The key setup ran already. To repeat it: pwsh -File `"$script`""
    }
    Write-Step "Running the key setup, $script"
    # Git brings a gpg, which a key setup may need.
    $tools = Join-Path (Split-Path (Split-Path (Find-Program git))) 'usr\bin'
    $path = $env:Path
    $env:Path = "$path;$tools"
    try { & (Find-Program pwsh) -NoProfile -ExecutionPolicy Bypass -File $script }
    finally { $env:Path = $path }
    if ($LASTEXITCODE) { throw "The key setup failed (exit code $LASTEXITCODE). Its own message is above." }
    $null = New-Item -ItemType Directory -Force (Split-Path $done)
    Set-Content $done $script
}

function Get-ProductVersion([string]$File) {
    $version = $null
    if ([version]::TryParse((Get-Item $File).VersionInfo.ProductVersion, [ref]$version)) { $version }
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

function Install-WinRebuild {
    $program = Join-Path $ProgramFolder 'win-rebuild.exe'
    if (Test-Path $program) {
        if ((Get-Sha256 $program) -eq $WinRebuildSha256) {
            Add-ToUserPath $ProgramFolder
            return Write-Step "win-rebuild $WinRebuildVersion is here already"
        }
        $installed = Get-ProductVersion $program
        if ($installed -and $installed -gt [version]$WinRebuildVersion) {
            Add-ToUserPath $ProgramFolder
            return Write-Step "win-rebuild $installed is here, which is newer than $WinRebuildVersion. It stays"
        }
    }
    Write-Step "Installing win-rebuild $WinRebuildVersion in $ProgramFolder"
    $new = Join-Path $ProgramFolder 'setup\win-rebuild.exe'
    $beside = Join-Path $PSScriptRoot 'win-rebuild.exe'
    if ((Test-Path $beside) -and (Get-Sha256 $beside) -eq $WinRebuildSha256) {
        $null = New-Item -ItemType Directory -Force (Split-Path $new)
        Copy-Item $beside $new -Force
    } else {
        Save-Download "$ReleasePage/download/v$WinRebuildVersion/win-rebuild.exe" $WinRebuildSha256 $new
    }
    # A switch starts this file once more for its administrator's step, so it has to be the same until the end.
    $running = Find-RunningWinRebuild $program
    if ($running) { throw "win-rebuild is running (process $($running.Id)), so it can't be replaced.`nWait until it is done." }
    try {
        if (Test-Path $program) { [IO.File]::Replace($new, $program, [NullString]::Value) }
        else { Move-Item $new $program }
    } catch {
        throw "$program can't be replaced: $($_.Exception.GetBaseException().Message)`nClose what uses it."
    }
    Add-ToUserPath $ProgramFolder
}

function Invoke-Switch {
    $program = Join-Path $ProgramFolder 'win-rebuild.exe'
    $config = "$Folder#$HostName"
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

function Invoke-Setup {
    if (Test-Administrator) {
        throw "This is an administrator's window, and Scoop and your settings belong to you, not to the administrator.`nOpen a normal one. Windows asks for permission where it is needed."
    }
    if (-not $WinRebuildSha256) {
        throw "This install.ps1 is from the source of nix-win and names no win-rebuild.`nTake the one of a release: $ReleasePage"
    }
    if ($Update) {
        Install-WinRebuild
        return Write-Step 'Done. Open a new terminal if this one does not find win-rebuild'
    }
    if ($Flake -match '^https?://[^/]*@' -or $Flake -match '://[^/@]*:[^/@]*@') {
        throw "The address of the flake has a login in it, which Git would write down in the clone.`nLeave it out: Git asks for it."
    }
    if (-not $Folder) {
        if ($Flake -notmatch '([^/\\:]+?)(\.git)?[/\\]*$') { throw 'Name the address of your flake with -Flake, or use -Update.' }
        $script:Folder = Join-Path $env:USERPROFILE $Matches[1]
    }
    $script:Folder = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Folder)
    if (-not $Flake -and -not (Test-Path (Join-Path $Folder 'flake.nix'))) {
        throw "$Folder has no flake.nix.`nName the address of your flake with -Flake."
    }
    Update-ProcessPath
    Install-WithWinget 'PowerShell 7' 'Microsoft.PowerShell' { Find-Program pwsh }
    Install-WithWinget 'Git' 'Git.Git' { Find-Program git }
    Install-WithWinget 'the Visual C++ runtime' 'Microsoft.VCRedist.2015+.x64' { Test-VcRuntime }
    Install-Scoop
    Get-Flake
    if ($KeySetup) { Invoke-KeySetup }
    Install-WinRebuild
    Invoke-Switch
}

function Start-Setup {
    try { Invoke-Setup }
    catch {
        $script:ExitCode = 1
        Write-Host "`nStopped: $($_.Exception.Message)" -ForegroundColor Red
        Write-Host 'Then run the same command again. It skips what is done.'
    }
}

# A test loads the functions with `.` and starts them itself.
if ($MyInvocation.InvocationName -ne '.') {
    Start-Setup
    exit $ExitCode
}
