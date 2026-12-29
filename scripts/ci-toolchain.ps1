<#
Sets up the Windows runner of the forge for the later steps of a job: the Visual C++ build tools, the Rust and just
that .mise.toml names, and the sh that just needs. The runner keeps what it installs in C:\ci-cache\nix-win.
#>
#requires -Version 7
param([string]$Cache = 'C:\ci-cache\nix-win')

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$miseVersion = '2026.12.15'
$miseSha256 = '4345c17c966052197a368ec7c25effeb249760c6ecf9158955a63318600303db'

function Find-BuildTools {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    }
}

# The runner does two jobs at a time, and both use the same folders.
$turn = [Threading.Mutex]::new($false, 'Global\nix-win-ci-toolchain')
try { $null = $turn.WaitOne() } catch [Threading.AbandonedMutexException] { 'an earlier job was stopped here' }
try {
    if (-not (Find-BuildTools)) {
        choco install visualstudio2022buildtools -y --no-progress --execution-timeout 7000 --package-parameters '--add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --locale en-US'
        # 3010 asks for a restart of Windows, which the compiler doesn't need.
        if ($LASTEXITCODE -notin 0, 3010 -or -not (Find-BuildTools)) { throw "choco couldn't install the build tools ($LASTEXITCODE)" }
    }
    "build tools: $(Find-BuildTools)"

    $folder = "$Cache\mise-$miseVersion"
    $mise = "$folder\mise\bin\mise.exe"
    if (-not (Test-Path $mise)) {
        $null = New-Item -ItemType Directory -Force $Cache
        $zip = "$Cache\mise.zip"
        Invoke-WebRequest "https://github.com/jdx/mise/releases/download/v$miseVersion/mise-v$miseVersion-windows-x64.zip" -OutFile $zip
        $found = (Get-FileHash $zip).Hash
        if ($found -ne $miseSha256) { throw "mise's zip has the hash $found, not the pinned one" }
        # A job that is killed here leaves no half of a mise under its name.
        foreach ($old in "$folder.new", $folder) { if (Test-Path $old) { Remove-Item $old -Recurse } }
        Expand-Archive $zip "$folder.new"
        Move-Item "$folder.new" $folder
    }

    # mise would send the job's token for the forge to GitHub.
    foreach ($name in 'GITHUB_TOKEN', 'GH_TOKEN', 'GITHUB_API_TOKEN', 'MISE_GITHUB_TOKEN', 'FORGEJO_TOKEN', 'GITEA_TOKEN') {
        Remove-Item "env:$name" -ErrorAction Ignore
    }
    $set = [ordered]@{ CARGO_HOME = "$Cache\cargo"; RUSTUP_HOME = "$Cache\rustup" }
    foreach ($name in $set.Keys) { Set-Item "env:$name" $set[$name] }
    $env:MISE_DATA_DIR = "$Cache\mise-data"
    $env:MISE_CACHE_DIR = "$Cache\mise-cache"
    $env:MISE_TRUSTED_CONFIG_PATHS = Split-Path $PSScriptRoot
    $env:MISE_YES = '1'
    $env:Path = "$env:CARGO_HOME\bin;$env:Path"
    & $mise install
    if ($LASTEXITCODE) { throw "mise install failed ($LASTEXITCODE)" }
    $set.RUSTUP_TOOLCHAIN = (& $mise env --json | ConvertFrom-Json).RUSTUP_TOOLCHAIN
    if (-not $set.RUSTUP_TOOLCHAIN) { throw 'mise names no Rust' }
    rustup component add --toolchain $set.RUSTUP_TOOLCHAIN clippy rustfmt
    if ($LASTEXITCODE) { throw "rustup couldn't add clippy and rustfmt ($LASTEXITCODE)" }
    $git = (Resolve-Path "$(git --exec-path)\..\..\..").Path
    $paths = @(& $mise bin-paths) + "$env:CARGO_HOME\bin" + "$git\bin"
} finally {
    $turn.ReleaseMutex()
}

# The runner scans its other folders for viruses, so the tests get this one.
$null = New-Item -ItemType Directory -Force $env:RUNNER_TEMP
$set.TEMP = $set.TMP = $env:RUNNER_TEMP
$set.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" } | Out-File -Append $env:GITHUB_ENV
# The last line comes first in the Path.
[array]::Reverse($paths)
$paths | Out-File -Append $env:GITHUB_PATH
$paths
