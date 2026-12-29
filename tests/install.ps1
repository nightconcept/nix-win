<#
Tests install.ps1 in the PowerShell that runs this file. Each PC here is a folder of its own with stand-ins for winget,
Scoop's installer, win-rebuild and every download, and a registry key of its own for the variables.
#>
param([Parameter(Mandatory)][string]$WinRebuilds)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$shell = (Get-Process -Id $PID).Path
# The git.exe that Git puts in the Path. The one below it needs more of the Path than a new PC has.
$realGit = (Resolve-Path "$(git --exec-path)\..\..\..\cmd\git.exe").Path
$realPwsh = (Get-Command pwsh.exe -CommandType Application | Select-Object -First 1).Source
$root = Join-Path ([IO.Path]::GetTempPath()) "nix-win-install-$(Get-Random)"
$registry = "Software\nix-win-test-$(Get-Random)"
$failures = 0

function Assert-That([bool]$IsTrue, [string]$What) {
    if ($IsTrue) { return }
    Write-Host "  FAILED: $What`n$($script:said -replace '(?m)^', '    | ')" -ForegroundColor Red
    $script:failures++
}

function Assert-Said([string]$Text) { Assert-That $script:said.Contains($Text) "it says '$Text'" }

function Write-File([string]$File, [string]$Text) {
    $null = New-Item -ItemType Directory -Force (Split-Path $File)
    [IO.File]::WriteAllText($File, $Text)
}

function Get-Hash([string]$File) { (Get-FileHash $File -Algorithm SHA256).Hash.ToLower() }

# Run git on a repo of the test, without the settings of this PC.
function Invoke-Git([string]$Folder) {
    $env:GIT_CONFIG_GLOBAL = 'NUL'
    & $realGit -C $Folder -c user.name=test -c user.email=test@example.com -c core.autocrlf=false @args
    if ($LASTEXITCODE) { throw "git $args failed" }
    Remove-Item env:GIT_CONFIG_GLOBAL
}

function New-Pc([string]$Name) {
    $pc = Join-Path $root $Name
    $null = New-Item -ItemType Directory -Force "$pc\start", "$pc\profile", "$pc\releases\download\v0.2.0"
    foreach ($key in 'user', 'machine') { $null = New-Item "HKCU:\$registry\$Name\$key" -Force }
    Set-ItemProperty "HKCU:\$registry\$Name\user" Path '%SystemRoot%\mine;' -Type ExpandString

    # What each id installs, and the Path that its installer leaves behind.
    Write-File "$pc\start\winget.cmd" (@"
@echo off
echo winget %3 %4 %5 %6>>"$pc\log.txt"
if exist "$pc\fail-%3" exit /b 5
if %3==Microsoft.PowerShell (
  mkdir "$pc\ps"
  echo @"$realPwsh" %%*>"$pc\ps\pwsh.cmd"
  reg add "HKCU\$registry\$Name\machine" /v Path /d "$pc\ps" /f >nul
)
if %3==Git.Git (
  mkdir "$pc\git\cmd"
  echo @"$realGit" %%*>"$pc\git\cmd\git.cmd"
  reg add "HKCU\$registry\$Name\machine" /v Path /d "$pc\ps;$pc\git\cmd" /f >nul
)
if %3==Microsoft.VCRedist.2015+.x64 reg add "HKCU\$registry\$Name\vc" /v Installed /t REG_DWORD /d 1 /f >nul
exit /b 0
"@ -replace "`r?`n", "`r`n")
    Write-File "$pc\scoop-installer.ps1" @"
param([string]`$ScoopDir)
Add-Content '$pc\log.txt' 'scoop'
if (Test-Path `$ScoopDir\*) { 'the folder is not empty'; exit 1 }
`$null = New-Item -ItemType Directory "`$ScoopDir\apps\scoop\current\bin"
Set-Content "`$ScoopDir\apps\scoop\current\bin\scoop.ps1" ''
if (Test-Path '$pc\fail-scoop') { exit 3 }
"@
    # As Git for Windows is set up.
    Write-File "$pc\gitconfig" "[core]`n`tautocrlf = true`n"
    Write-File "$pc\repo\flake.nix" "{ }`n"
    Write-File "$pc\repo\scripts\keys.ps1" @"
Add-Content '$pc\log.txt' "keys `$(`$PSVersionTable.PSVersion.Major) `$(`$env:Path.EndsWith('git\usr\bin'))"
if (Test-Path '$pc\fail-keys') { exit 4 }
"@
    Invoke-Git "$pc\repo" init -q
    Invoke-Git "$pc\repo" add .
    Invoke-Git "$pc\repo" commit -q -m one
    Copy-Item "$WinRebuilds\0.2.0.exe" "$pc\releases\download\v0.2.0\win-rebuild.exe"
    Copy-Item "$repo\install.ps1" "$pc\install.ps1"

    # install.ps1 itself, with the places of this PC in it.
    Write-File "$pc\run.ps1" @"
param([string]`$Flake, [string]`$Folder, [string]`$HostName, [string]`$KeySetup, [switch]`$Update)
. '$pc\install.ps1' @PSBoundParameters
`$WinRebuildVersion = '0.2.0'
`$WinRebuildSha256 = '$(Get-Hash "$WinRebuilds\0.2.0.exe")'
`$ReleasePage = '$(([Uri]"$pc\releases").AbsoluteUri)'
`$ScoopInstallerUrl = '$(([Uri]"$pc\scoop-installer.ps1").AbsoluteUri)'
`$ScoopInstallerSha256 = '$(Get-Hash "$pc\scoop-installer.ps1")'
`$UserEnvironment = 'HKCU:\$registry\$Name\user'
`$MachineEnvironment = 'HKCU:\$registry\$Name\machine'
`$VcRuntime = 'HKCU:\$registry\$Name\vc'
function Test-Administrator { Test-Path '$pc\is-administrator' }
# A win-rebuild whose path Windows hides, for as many looks as the file says.
function Get-Process {
    `$looks = [int](Get-Content '$pc\hidden.txt' -ErrorAction Ignore)
    if (-not `$looks) { return Microsoft.PowerShell.Management\Get-Process @args }
    Set-Content '$pc\hidden.txt' (`$looks - 1)
    [pscustomobject]@{ Id = 4711; Path = `$null }
}
function Send-EnvironmentChange { Add-Content '$pc\log.txt' 'path' }
Start-Setup
exit `$ExitCode
"@
    $pc
}

# Runs install.ps1 on a PC, with what the user types. Keeps what it says, its exit code and what it started.
function Invoke-Install([string]$Pc, [string]$Answer, [string[]]$Arguments, [string]$Script = 'run.ps1') {
    $set = @{
        Path = "$Pc\start;$env:SystemRoot\System32;$env:SystemRoot"
        USERPROFILE = "$Pc\profile"
        LOCALAPPDATA = "$Pc\profile\AppData\Local"
        SCOOP = $null
        GIT_CONFIG_GLOBAL = "$Pc\gitconfig"
        STAND_IN = $Pc
    }
    $before = @{}
    foreach ($name in $set.Keys) {
        $before[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $set[$name])
    }
    Remove-Item "$Pc\log.txt" -ErrorAction Ignore
    $ErrorActionPreference = 'Continue'
    try {
        $script:said = ($Answer | & $shell -NoProfile -ExecutionPolicy Bypass -File "$Pc\$Script" @Arguments 2>&1 | Out-String)
        $script:code = $LASTEXITCODE
    } finally {
        foreach ($name in $before.Keys) { [Environment]::SetEnvironmentVariable($name, $before[$name]) }
    }
    $script:log = @(Get-Content "$Pc\log.txt" -ErrorAction Ignore)
}

function Assert-Log([string[]]$Wanted) {
    Assert-That (($script:log -join '|') -eq ($Wanted -join '|')) "it started '$($Wanted -join '|')', not '$($script:log -join '|')'"
}

function Test-Case([string]$Name, [scriptblock]$Test) {
    Write-Host "test: $Name"
    & $Test
}

# PowerShell 7 puts its own folder in the Path when it starts, so there it is never missing.
$powershell7 = @(if ($PSVersionTable.PSVersion.Major -lt 7) { 'winget Microsoft.PowerShell --exact --source winget' })
$git = 'winget Git.Git --exact --source winget'
$runtime = 'winget Microsoft.VCRedist.2015+.x64 --exact --source winget'

try {
    Test-Case 'a fresh PC is set up, and a second run installs nothing' {
        $pc = New-Pc fresh
        $address = ([Uri]"$pc\repo").AbsoluteUri
        $config = "$pc\profile\repo#desk"
        $arguments = '-Flake', $address, '-HostName', 'desk', '-KeySetup', 'scripts\keys.ps1'
        Invoke-Install $pc 'yes' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Log ($powershell7 + @($git, $runtime, 'scoop', 'keys 7 True', 'path',
            "win-rebuild dry-activate --flake $config", "win-rebuild switch --flake $config"))
        $program = "$pc\profile\AppData\Local\Programs\nix-win"
        $path = (Get-Item "HKCU:\$registry\fresh\user").GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        Assert-That ($path -eq "%SystemRoot%\mine;$program") "the user's Path is kept and extended, not '$path'"
        Assert-That ([IO.File]::ReadAllText("$pc\profile\repo\flake.nix") -eq "{ }`n") 'the clone has the line ends of the repo'

        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Log "win-rebuild dry-activate --flake $config"
        Assert-Said "win-rebuild switch --flake `"$config`""
    }

    Test-Case 'after a stop at each step the same command goes on' {
        $pc = New-Pc stopped
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri, '-Folder', "$pc\my config", '-HostName', 'desk', '-KeySetup', 'scripts\keys.ps1'
        $release = "$pc\releases\download\v0.2.0\win-rebuild.exe"
        $keys = 'keys 7 True'
        $list = "win-rebuild dry-activate --flake $pc\my config#desk"

        # Each stop is made, seen and taken away. The next run starts with the step that stopped.
        $stops = @(
            if ($powershell7) {
                @{ Fail = 'fail-Microsoft.PowerShell'; Says = "winget didn't install PowerShell 7 (exit code 5)"; Log = $powershell7 }
            }
            @{ Fail = 'fail-Git.Git'; Says = "winget didn't install Git (exit code 5)"; Log = $powershell7 + $git }
            @{ Fail = 'fail-Microsoft.VCRedist.2015+.x64'; Says = "winget didn't install the Visual C++ runtime"; Log = @($git, $runtime) }
            @{ Fail = 'fail-scoop'; Says = "Scoop's installer failed (exit code 3)"; Log = @($runtime, 'scoop') }
            @{ Move = "$pc\repo"; Says = "Git couldn't clone the repo"; Log = @('scoop') }
            @{ Fail = 'fail-keys'; Says = 'The key setup failed (exit code 4)'; Log = @($keys) }
            @{ Move = $release; Says = 'win-rebuild.exe failed: '; Log = @($keys) }
            @{ Damage = $release; Says = "isn't the expected file, so it was deleted"; Log = @() }
            @{ Fail = 'fail-dry-activate'; Says = "win-rebuild couldn't list the changes"; Log = @('path', $list) }
        )
        foreach ($stop in $stops) {
            if ($stop['Fail']) { Write-File "$pc\$($stop.Fail)" '' }
            if ($stop['Move']) { Move-Item $stop.Move "$pc\moved" }
            if ($stop['Damage']) { Add-Content $stop.Damage 'more' }
            # What a clone leaves that was killed.
            Write-File "$pc\my config.nix-win-partial\flake.nix" 'half'
            Invoke-Install $pc 'yes' $arguments
            Assert-That ($code -eq 1) "exit code 1, not $code"
            Assert-Said $stop.Says
            Assert-Said 'Then run the same command again'
            Assert-Log $stop.Log
            if ($stop['Fail']) { Remove-Item "$pc\$($stop.Fail)" }
            if ($stop['Move']) { Move-Item "$pc\moved" $stop.Move }
            if ($stop['Damage']) { Copy-Item "$WinRebuilds\0.2.0.exe" $stop.Damage -Force }
        }
        $aside = @(Get-Item "$pc\profile\scoop.unfinished-*")
        Assert-That ($aside.Count -eq 1) 'the unfinished Scoop is kept beside the new one'

        Write-File "$pc\fail-switch" ''
        Invoke-Install $pc 'yes' $arguments
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said 'The switch did not do everything'
        Remove-Item "$pc\fail-switch"
        Invoke-Install $pc 'y' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Log @($list, "win-rebuild switch --flake $pc\my config#desk")
    }

    Test-Case 'an update replaces win-rebuild, but not while it runs and not with an older one' {
        $pc = New-Pc update
        $folder = "$pc\profile\AppData\Local\Programs\nix-win"
        $program = "$folder\win-rebuild.exe"
        $new = Get-Hash "$WinRebuilds\0.2.0.exe"
        $null = New-Item -ItemType Directory $folder
        Copy-Item "$WinRebuilds\0.1.0.exe" $program
        $old = Get-Hash $program

        $running = Start-Process $program wait -PassThru -WindowStyle Hidden
        try {
            Invoke-Install $pc '' '-Update'
            Assert-That ($code -eq 1) "exit code 1, not $code"
            Assert-Said "win-rebuild is running (process $($running.Id))"
            Assert-That ((Get-Hash $program) -eq $old) 'the running one stays'
        } finally {
            $running.Kill()
            $running.WaitForExit()
        }

        Write-File "$pc\hidden.txt" '99'
        Invoke-Install $pc '' '-Update'
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said 'win-rebuild is running (process 4711)'
        Assert-That ((Get-Hash $program) -eq $old) "one of an administrator's step stays"
        Remove-Item "$pc\hidden.txt"

        $open = [IO.File]::Open($program, 'Open', 'Read', 'Read')
        try { Invoke-Install $pc '' '-Update' } finally { $open.Dispose() }
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said "can't be replaced"
        Assert-That ((Get-Hash $program) -eq $old) 'the open one stays'

        # One that is just ending is no reason to stop.
        Write-File "$pc\hidden.txt" '2'
        Invoke-Install $pc '' '-Update'
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Log 'path'
        Assert-That ((Get-Hash $program) -eq $new) 'the new one is there'

        Add-Content $program 'damage'
        Remove-Item "$pc\releases" -Recurse
        Copy-Item "$WinRebuilds\0.2.0.exe" "$pc\win-rebuild.exe"
        Invoke-Install $pc '' '-Update'
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-That ((Get-Hash $program) -eq $new) 'a damaged one is replaced by the file beside install.ps1'

        Copy-Item "$WinRebuilds\0.3.0.exe" $program -Force
        Invoke-Install $pc '' '-Update'
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Said 'win-rebuild 0.3.0 is here, which is newer than 0.2.0'
        Assert-That ((Get-Hash $program) -eq (Get-Hash "$WinRebuilds\0.3.0.exe")) 'the newer one stays'
    }

    Test-Case 'what cannot work is refused before anything is installed' {
        $pc = New-Pc refused
        $refused = {
            param([string]$Says, [string[]]$Arguments, [string]$Script = 'run.ps1')
            Invoke-Install $pc 'yes' $Arguments $Script
            Assert-That ($code -eq 1) "exit code 1, not $code"
            Assert-Said $Says
            Assert-Log @()
        }
        & $refused 'names no win-rebuild' @('-Update') 'install.ps1'
        & $refused 'Name the address of your flake' @()
        & $refused 'has a login in it' @('-Flake', 'https://me:hunter2@example.com/me/repo')
        Assert-That (-not $said.Contains('hunter2')) "the password isn't shown"
        & $refused 'has no flake.nix' @('-Folder', "$pc\nothing")
        Write-File "$pc\is-administrator" ''
        & $refused "This is an administrator's window" @('-Update')
        Remove-Item "$pc\is-administrator"

        # Folders of someone else stay as they are.
        Write-File "$pc\profile\repo\mine.txt" 'mine'
        Write-File "$pc\profile\scoop\mine.txt" 'mine'
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri
        Invoke-Install $pc 'yes' $arguments
        Assert-Said 'has files in it but no Scoop'
        Remove-Item "$pc\profile\scoop" -Recurse
        Invoke-Install $pc 'yes' $arguments
        Assert-Said 'has files in it but no flake.nix'
        Assert-That (Test-Path "$pc\profile\repo\mine.txt") "the folder in the way stays"
        $pc = New-Pc no-winget
        Remove-Item "$pc\start\winget.cmd"
        Invoke-Install $pc 'yes' $arguments
        Assert-Said 'Install or update App Installer from the Microsoft Store'
    }
} finally {
    Remove-Item "HKCU:\$registry" -Recurse -ErrorAction Ignore
    Remove-Item $root -Recurse -Force -ErrorAction Ignore
}
if ($failures) { Write-Host "$failures failed" -ForegroundColor Red; exit 1 }
Write-Host "all passed in PowerShell $($PSVersionTable.PSVersion)"
