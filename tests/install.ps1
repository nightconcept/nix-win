<#
Tests install.ps1 in the PowerShell that runs this file. Each PC here is a folder of its own with stand-ins for winget,
Scoop's installer, win-rebuild and every download, and a registry key of its own for the variables.
#>
param([Parameter(Mandatory)][string]$WinRebuilds, [int]$Part = 0, [int]$Parts = 1)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$shell = (Get-Process -Id $PID).Path
# The git.exe that Git puts in the Path. The one below it needs more of the Path than a new PC has.
$realGit = (Resolve-Path "$(git --exec-path)\..\..\..\cmd\git.exe").Path
# The first one in the Path can be a shim, which finds nothing with the Path of a new PC.
$realPwsh = pwsh -NoProfile -Command '(Get-Process -Id $PID).Path'
$root = Join-Path ([IO.Path]::GetTempPath()) "nix-win-install-$(Get-Random)"
$registry = "Software\nix-win-test-$(Get-Random)"
$failures = 0
$cases = 0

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

function Invoke-Git([string]$Folder) {
    $env:GIT_CONFIG_GLOBAL = 'NUL'
    & $realGit -C $Folder -c user.name=test -c user.email=test@example.com -c core.autocrlf=false @args
    if ($LASTEXITCODE) { throw "git $args failed" }
    Remove-Item env:GIT_CONFIG_GLOBAL
}

function New-Pc([string]$Name) {
    $pc = Join-Path $root $Name
    $null = New-Item -ItemType Directory -Force "$pc\start", "$pc\profile", "$pc\releases\download\v0.2.0"
    foreach ($key in 'user', 'machine') {
        # New-Item -Force lists the keys on the way, which can fail while another part of the tests deletes one.
        [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("$registry\$Name\$key").Dispose()
    }
    Set-ItemProperty "HKCU:\$registry\$Name\user" Path '%SystemRoot%\mine;' -Type ExpandString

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
  >"$pc\git\cmd\git.cmd" echo @if %%1==clone if exist "$pc\slow-git" "$realPwsh" -NoProfile -File "$pc\wait.ps1" git
  >>"$pc\git\cmd\git.cmd" echo @"$realGit" %%*
  reg add "HKCU\$registry\$Name\machine" /v Path /d "$pc\ps;$pc\git\cmd" /f >nul
)
if %3==Microsoft.VCRedist.2015+.x64 reg add "HKCU\$registry\$Name\vc" /v Installed /t REG_DWORD /d 1 /f >nul
exit /b 0
"@ -replace "`r?`n", "`r`n")
    Write-File "$pc\scoop-installer.ps1" @"
param([string]`$ScoopDir)
Add-Content '$pc\log.txt' 'scoop'
if (Test-Path '$pc\slow-scoop') { & '$pc\wait.ps1' scoop }
if (Test-Path '$pc\slow-helper') {
    Start-Process '$realPwsh' '-NoProfile -File "$pc\wait.ps1" helper' -NoNewWindow -RedirectStandardOutput '$pc\helper.txt'
}
if (Test-Path '$pc\fail-scoop-early') { exit 1 }
if (Test-Path `$ScoopDir\*) { 'the folder is not empty'; exit 1 }
`$null = New-Item -ItemType Directory "`$ScoopDir\apps\scoop\current\bin"
Set-Content "`$ScoopDir\apps\scoop\current\bin\scoop.ps1" ''
if (Test-Path '$pc\fail-scoop') { exit 3 }
`$null = New-Item -ItemType Directory "`$ScoopDir\shims"
Set-Content "`$ScoopDir\shims\scoop.ps1" ''
if (Test-Path '$pc\fail-scoop-at-shims') { exit 3 }
if (Test-Path '$pc\fail-scoop-in-shim') { `$null = New-Item "`$ScoopDir\shims\scoop.cmd"; exit 3 }
Set-Content "`$ScoopDir\shims\scoop.cmd" ''
if (Test-Path '$pc\fail-scoop-at-path') { exit 3 }
`$key = Get-Item 'HKCU:\$registry\$Name\user'
`$old = `$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
Set-ItemProperty 'HKCU:\$registry\$Name\user' Path "`$ScoopDir\shims;`$old" -Type ExpandString
"@
    # Says that it is there, and ends when its slow- file is gone. Without a limit, a broken lock would hang the tests.
    Write-File "$pc\wait.ps1" @"
param([string]`$Name)
Set-Content "$pc\waits-`$Name" ''
foreach (`$try in 1..600) { if (Test-Path "$pc\slow-`$Name") { Start-Sleep -Milliseconds 50 } }
"@
    # As Git for Windows is set up.
    Write-File "$pc\gitconfig" "[core]`n`tautocrlf = true`n"
    Write-File "$pc\repo\flake.nix" "{ }`n"
    Write-File "$pc\repo\scripts\keys.ps1" @"
Add-Content '$pc\log.txt' "keys `$(`$PSVersionTable.PSVersion.Major) `$([bool](Get-Command gpg.exe -ErrorAction Ignore))"
if (Test-Path '$pc\fail-keys') { exit 4 }
"@
    Invoke-Git "$pc\repo" init -q
    Invoke-Git "$pc\repo" add .
    Invoke-Git "$pc\repo" commit -q -m one
    Copy-Item "$WinRebuilds\0.2.0.exe" "$pc\releases\download\v0.2.0\win-rebuild.exe"
    Copy-Item "$repo\install.ps1" "$pc\install.ps1"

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
# Windows hides the path of a win-rebuild for as many looks as the file says.
function Get-Process {
    if (Test-Path '$pc\tamper') { Get-Item "`$ProgramFolder\setup\run-*\win-rebuild.exe" | Add-Content -Value 'other' }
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

# With KillAt, only the install.ps1 itself is killed once that file is there, and what it started goes on.
function Invoke-Install([string]$Pc, [string]$Answer, [string[]]$Arguments, [string]$Script = 'run.ps1', [string]$Scoop, [string]$KillAt, [switch]$Unread) {
    $set = @{
        Path = "$Pc\start;$env:SystemRoot\System32;$env:SystemRoot"
        USERPROFILE = "$Pc\profile"
        LOCALAPPDATA = "$Pc\profile\AppData\Local"
        SCOOP = $(if ($Scoop) { $Scoop })
        XDG_CONFIG_HOME = $null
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
        if ($KillAt -or $Unread) {
            $run = Start-Process $shell "-NoProfile -ExecutionPolicy Bypass -File `"$Pc\$Script`" $Arguments" -PassThru -WindowStyle Hidden
            # Makes ExitCode work in Windows PowerShell.
            $null = $run.Handle
        }
        if ($Unread) {
            $run.WaitForExit()
            $script:said = ''
            $script:code = $run.ExitCode
        } elseif ($KillAt) {
            foreach ($try in 1..600) { if ((Test-Path $KillAt) -or $run.HasExited) { break }; Start-Sleep -Milliseconds 100 }
            Assert-That (Test-Path $KillAt) "it came to $KillAt"
            $run.Kill()
            $run.WaitForExit()
        } else {
            $script:said = ($Answer | & $shell -NoProfile -ExecutionPolicy Bypass -File "$Pc\$Script" @Arguments 2>&1 | Out-String)
            $script:code = $LASTEXITCODE
        }
    } finally {
        foreach ($name in $before.Keys) { [Environment]::SetEnvironmentVariable($name, $before[$name]) }
    }
    $script:log = @(Get-Content "$Pc\log.txt" -Encoding UTF8 -ErrorAction Ignore)
}

function Assert-Log([string[]]$Wanted) {
    Assert-That (($script:log -join '|') -eq ($Wanted -join '|')) "it started '$($Wanted -join '|')', not '$($script:log -join '|')'"
}

function Test-Case([string]$Name, [scriptblock]$Test) {
    if ($script:cases++ % $Parts -ne $Part) { return }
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
        Assert-That ($path -eq "$pc\profile\scoop\shims;%SystemRoot%\mine;$program") "the user's Path is kept and extended, not '$path'"
        Assert-That ([IO.File]::ReadAllText("$pc\profile\repo\flake.nix") -eq "{ }`n") 'the clone has the line ends of the repo'
        $left = (Get-ChildItem "$program\setup" | Sort-Object Name).Name -join ' '
        Assert-That ($left -eq 'keys-done.txt lock') "only the notes and locks of the setup are left, not '$left'"

        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Log "win-rebuild dry-activate --flake $config"
        Assert-Said "win-rebuild switch --flake `"$config`""

        Invoke-Install $pc '' @('-Flake', $address)
        Assert-Log "win-rebuild dry-activate --flake $pc\profile\repo"
    }

    Test-Case 'after a stop at each step the same command goes on' {
        $pc = New-Pc stopped
        # Has what a wildcard would read as another name, and a letter that most code pages lack.
        $folder = "$pc\my [$([char]0x141)] config"
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri, '-Folder', "$folder/", '-HostName', 'desk', '-KeySetup', 'scripts\keys.ps1'
        $release = "$pc\releases\download\v0.2.0\win-rebuild.exe"
        $keys = 'keys 7 True'
        $list = "win-rebuild dry-activate --flake $folder#desk"
        $someoneElses = "$folder.nix-win-partial\mine.txt"
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($someoneElses))
        [IO.File]::WriteAllText($someoneElses, 'mine')

        # The next run starts with the step that stopped.
        $stops = @(
            if ($powershell7) {
                @{ Fail = 'fail-Microsoft.PowerShell'; Says = "winget didn't install PowerShell 7 (exit code 5)"; Log = $powershell7 }
            }
            @{ Fail = 'fail-Git.Git'; Says = 'If it asks for a restart, restart Windows'; Log = $powershell7 + $git }
            @{ Fail = 'fail-Microsoft.VCRedist.2015+.x64'; Says = "winget didn't install the Visual C++ runtime"; Log = @($git, $runtime) }
            @{ Fail = 'fail-scoop'; Says = "Scoop's installer failed (exit code 3)"; Log = @($runtime, 'scoop'); Rename = "$pc\profile\scoop" }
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
            Invoke-Install $pc 'yes' $arguments
            Assert-That ($code -eq 1) "exit code 1, not $code"
            Assert-Said $stop.Says
            Assert-Said 'Then run the same command again'
            Assert-Log $stop.Log
            if ($stop['Fail']) { Remove-Item "$pc\$($stop.Fail)" }
            if ($stop['Move']) { Move-Item "$pc\moved" $stop.Move }
            if ($stop['Damage']) { Copy-Item "$WinRebuilds\0.2.0.exe" $stop.Damage -Force }
            if ($stop['Rename']) { Rename-Item $stop.Rename 'renamed' }
        }
        Assert-That ([IO.File]::Exists($someoneElses)) "a folder beside the clone that isn't ours stays"
        Assert-That (@(Get-ChildItem $pc -Filter 'my *').Count -eq 2) 'a clone that failed leaves nothing'

        Write-File "$pc\fail-switch" ''
        Invoke-Install $pc 'yes' $arguments
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said 'The switch did not do everything'
        Remove-Item "$pc\fail-switch"
        Invoke-Install $pc 'y' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Log @($list, "win-rebuild switch --flake $folder#desk")
    }

    Test-Case 'no folder of Scoop is moved or deleted, and only a complete one is used' {
        $pc = New-Pc scoop
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri
        $scoop = "$pc\profile\scoop"
        $list = { (Get-ChildItem "$pc\profile" -Recurse -Force -Filter '*scoop*').FullName -join '|' }

        Write-File "$pc\fail-scoop-early" ''
        Invoke-Install $pc '' $arguments
        Assert-Said "Scoop's installer failed (exit code 1)"
        Assert-That (-not $said.Contains('Then rename')) 'there is nothing to rename'
        Remove-Item "$pc\fail-scoop-early"

        # In a folder with only a user's own file, and after a stop before and after the first shim.
        $stops = @(
            @{ Fail = ''; Missing = 'apps\scoop\current\bin\scoop.ps1, shims\scoop.ps1, shims\scoop.cmd' }
            @{ Fail = 'fail-scoop'; Missing = 'shims\scoop.ps1, shims\scoop.cmd' }
            @{ Fail = 'fail-scoop-at-shims'; Missing = 'shims\scoop.cmd' }
            @{ Fail = 'fail-scoop-in-shim'; Missing = 'shims\scoop.cmd' }
        )
        foreach ($stop in $stops) {
            if ($stop.Fail) {
                Write-File "$pc\$($stop.Fail)" ''
                Invoke-Install $pc '' $arguments
                Assert-Said "Scoop's installer failed (exit code 3)"
                Assert-Said "Missing: $($stop.Missing)."
                Remove-Item "$pc\$($stop.Fail)"
            } else { Write-File "$scoop\mine.txt" 'mine' }
            $before = & $list
            Invoke-Install $pc '' $arguments
            Assert-That ($code -eq 1) "exit code 1, not $code"
            Assert-Log @()
            Assert-Said "$scoop has files in it but no complete Scoop. Missing: $($stop.Missing)."
            Assert-Said 'also in its folder persist'
            Assert-Said "Then rename $scoop."
            Assert-That ((& $list) -eq $before) 'every folder stays as it was'
            Rename-Item $scoop "$([IO.Path]::GetFileName($scoop))-$($stop.Fail)-aside"
        }

        # What the installer does after the shims is done by the next run.
        Write-File "$pc\fail-scoop-at-path" ''
        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Said "Scoop is here already, in $scoop"
        $path = (Get-Item "HKCU:\$registry\scoop\user").GetValue('Path')
        Assert-That (($path -split ';') -contains "$scoop\shims") "its shims are in the Path, not only '$path'"
        Assert-That (-not (Test-Path "$pc\profile\.config")) "the settings of Scoop don't name the default folder"
    }

    Test-Case 'a complete Scoop in another folder is found again without the variable SCOOP' {
        $pc = New-Pc other-scoop
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri
        $settings = "$pc\profile\.config\scoop\config.json"
        $far = "$pc\far $([char]0x141)"
        foreach ($file in 'apps\scoop\current\bin\scoop.ps1', 'shims\scoop.ps1', 'shims\scoop.cmd') {
            $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName("$far\$file"))
            [IO.File]::WriteAllText("$far\$file", '#')
        }
        # Someone who has the variable needs no setting.
        Set-ItemProperty "HKCU:\$registry\other-scoop\user" SCOOP $far
        Invoke-Install $pc '' $arguments -Scoop "$far\"
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-That (-not (Test-Path $settings)) 'the variable is enough'
        Remove-ItemProperty "HKCU:\$registry\other-scoop\user" SCOOP

        $mine = '{ "aria2-enabled": false, "alias": { "up": "x" } }'
        Write-File $settings $mine
        $null = New-Item -ItemType HardLink "$pc\same-file.json" -Target $settings
        Invoke-Install $pc '' $arguments -Scoop "$far\"
        Assert-That ([IO.File]::ReadAllText("$pc\same-file.json") -eq $mine) 'the settings are replaced as a whole, not written over'
        Assert-That (@(Get-ChildItem (Split-Path $settings)).Count -eq 1) 'nothing is left beside the settings'
        $written = [IO.File]::ReadAllText($settings)
        $config = $written | ConvertFrom-Json
        Assert-That ($config.root_path -eq $far -and $config.'aria2-enabled' -eq $false -and $config.alias.up -eq 'x') "the folder is added to the settings, not '$written'"
        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-That ($log -notcontains 'scoop') "Scoop's installer isn't started"
        Assert-That ([IO.File]::ReadAllText($settings) -eq $written) 'settings that name a folder stay'
    }

    Test-Case 'what a killed run started keeps the next one away' {
        $pc = New-Pc killed
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri
        $setup = "$pc\profile\AppData\Local\Programs\nix-win\setup"
        $list = { (@(Get-ChildItem $setup -Recurse) + @(Get-ChildItem "$pc\profile")).FullName -join '|' }
        foreach ($name in 'scoop', 'git') {
            Write-File "$pc\slow-$name" ''
            Invoke-Install $pc '' $arguments -KillAt "$pc\waits-$name"
            $before = & $list
            Invoke-Install $pc '' $arguments
            Assert-That ($code -eq 1) "exit code 1, not $code"
            Assert-Said "Scoop's installer or git, started by an install.ps1 that was stopped, is still at work"
            Assert-Log @()
            Assert-That ((& $list) -eq $before) "what it uses isn't cleaned up"

            Remove-Item "$pc\slow-$name"
            foreach ($try in 1..200) {
                try { Get-Item "$setup\child-*.lock" | ForEach-Object { $_.Open('Open', 'Read', 'None').Dispose() }; break } catch { Start-Sleep -Milliseconds 100 }
            }
        }
        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Said "Scoop is here already, in $pc\profile\scoop"
        Assert-That (-not (Test-Path "$setup\child-*")) 'the locks of the killed ones are gone'
    }

    Test-Case 'a helper that lives on after its work keeps nobody away' {
        $pc = New-Pc helper
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri
        Write-File "$pc\slow-helper" ''
        # Unread, since the helper would keep the output open too, and so stopped before the question at the end.
        Write-File "$pc\fail-dry-activate" ''
        Invoke-Install $pc '' $arguments -Unread
        Assert-That ($code -eq 1 -and $log[-1] -like 'win-rebuild dry-activate*') "it came to the end, not to '$($log -join '|')'"
        foreach ($try in 1..100) { if (Test-Path "$pc\waits-helper") { break }; Start-Sleep -Milliseconds 100 }
        Assert-That (Test-Path "$pc\waits-helper") 'the helper runs'
        Invoke-Install $pc '' '-Update'
        Assert-That ($code -eq 0) "exit code 0, not $code"
        $helper = "$pc\helper.txt"
        $isOpen = try { [IO.File]::Open($helper, 'Open', 'Read', 'None').Dispose(); $false } catch { $true }
        Assert-That $isOpen 'the helper still ran then'
        Remove-Item "$pc\slow-helper"
    }

    Test-Case 'Scoop is found where its settings say it is' {
        $pc = New-Pc scoop-settings
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri, '-Folder', "$pc\flake\"
        $settings = "$pc\profile\.config\scoop\config.json"
        foreach ($file in 'apps\scoop\current\bin\scoop.ps1', 'shims\scoop.ps1', 'shims\scoop.cmd') { Write-File "$pc\far\$file" '#' }
        Write-File $settings (ConvertTo-Json @{ root_path = "$pc\far" })
        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-Said "Scoop is here already, in $pc\far"
        Assert-That ($log -notcontains 'scoop') "Scoop's installer isn't started"

        Write-File $settings '{ "gh_token": "hunter2"'
        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said "aren't valid JSON"
        Assert-That (-not $said.Contains('hunter2')) "what is in the settings isn't shown"

        # Scoop's own installer does nothing when there is a scoop command, and reports success.
        Remove-Item $settings
        Write-File "$pc\start\scoop.cmd" ''
        Invoke-Install $pc '' $arguments
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said 'Set the variable SCOOP to the folder of your Scoop'
    }

    Test-Case 'the Path keeps its kind' {
        $pc = New-Pc path
        $key = "HKCU:\$registry\path\user"
        $program = "$pc\profile\AppData\Local\Programs\nix-win"
        $read = { $item = Get-Item $key; "$($item.GetValueKind('Path')) $($item.GetValue('Path', '', 'DoNotExpandEnvironmentNames'))" }
        Set-ItemProperty $key Path '%SystemRoot%\literal' -Type String
        Invoke-Install $pc '' '-Update'
        Assert-That ((& $read) -eq "String %SystemRoot%\literal;$program") "it is plain text still, not '$(& $read)'"
        Remove-ItemProperty $key Path
        Invoke-Install $pc '' '-Update'
        Assert-That ((& $read) -eq "ExpandString $program") "a new one can have variables, not '$(& $read)'"
    }

    Test-Case 'one run at a time, and only checked files are put in place' {
        $pc = New-Pc turns
        $setup = "$pc\profile\AppData\Local\Programs\nix-win\setup"
        $program = "$pc\profile\AppData\Local\Programs\nix-win\win-rebuild.exe"
        Write-File "$setup\run-killed\win-rebuild.exe" 'half'
        # This one lets others in, so it is the new run that has to insist on being alone.
        $other = [IO.File]::Open("$setup\lock", 'OpenOrCreate', 'ReadWrite', 'ReadWrite')
        try { Invoke-Install $pc '' '-Update' } finally { $other.Dispose() }
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said 'Another install.ps1 of yours is at work'
        Assert-That (Test-Path "$setup\run-killed") "the other run's files stay"

        Write-File "$pc\tamper" ''
        Invoke-Install $pc '' '-Update'
        Remove-Item "$pc\tamper"
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said "The new win-rebuild.exe isn't the expected file"
        Assert-That (-not (Test-Path $program)) "a file that changed after its check isn't installed"

        Invoke-Install $pc '' '-Update'
        Assert-That ($code -eq 0) "exit code 0, not $code"
        Assert-That (-not (Test-Path "$setup\run-*")) 'nothing is left of the killed run'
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
        Assert-Said 'win-rebuild says it is version 0.3.0, which is newer than 0.2.0'
        Assert-That ((Get-Hash $program) -eq (Get-Hash "$WinRebuilds\0.3.0.exe")) 'the newer one stays'

        Invoke-Install $pc 'yes' @('-Flake', ([Uri]"$pc\repo").AbsoluteUri)
        Assert-That ($code -eq 1) "exit code 1, not $code"
        Assert-Said 'Take install.ps1 of the release v0.3.0'
        Assert-Said 'keep a copy of that file'
        Assert-Log @()
    }

    Test-Case 'an address that can have a secret in it is refused without showing it' {
        . "$repo\install.ps1"
        $secrets = 'https://me:hunter2@example.invalid/me/repo', 'https://hunter2@example.invalid/me/repo',
            'https://me:hunt/hunter2@example.invalid/repo', 'https://example.invalid/repo?access_token=hunter2',
            'https://example.invalid/repo#hunter2', 'ssh://me:hunter2@example.invalid/repo',
            '//me:hunter2@example.invalid/repo', 'me:hunter2@example.invalid/repo', 'example.invalid/repo?token=hunter2'
        foreach ($address in $secrets) {
            $said = try { Assert-NoSecret $address; 'accepted' } catch { "$_" }
            Assert-That ($said -like '*has a login, a `? or a # in it*' -and $said -notmatch 'hunter2|example\.invalid') "$address is refused, not '$said'"
        }
        $plain = '', 'https://example.invalid:3000/me/repo.git', 'ssh://git@example.invalid:22/me/repo',
            'git@example.invalid:me/repo.git', 'file:///C:/repo', 'D:\a@b\c#\repo', '..\repo'
        foreach ($address in $plain) {
            $said = try { Assert-NoSecret $address; 'accepted' } catch { "$_" }
            Assert-That ($said -eq 'accepted') "'$address' is accepted"
        }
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
        & $refused 'has a login, a ? or a # in it' @('-Flake', 'https://example.invalid/repo?access_token=hunter2')
        Assert-That (-not $said.Contains('hunter2') -and -not $said.Contains('example.invalid')) "the address isn't shown"
        & $refused 'Write it without a backslash at its end' @('-Flake', 'https://example.invalid/repo', '-Folder', "$pc\a#b")
        & $refused 'is a whole drive' @('-Flake', 'https://example.invalid/repo', '-Folder', "$env:SystemDrive\")
        & $refused 'has no flake.nix' @('-Folder', "$pc\nothing")
        Write-File "$pc\is-administrator" ''
        & $refused "This is an administrator's window" @('-Update')
        Remove-Item "$pc\is-administrator"

        # Folders of someone else stay as they are.
        Write-File "$pc\profile\repo\mine.txt" 'mine'
        Write-File "$pc\profile\scoop\mine.txt" 'mine'
        $arguments = '-Flake', ([Uri]"$pc\repo").AbsoluteUri
        Invoke-Install $pc 'yes' $arguments
        Assert-Said 'has files in it but no complete Scoop'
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
