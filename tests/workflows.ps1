#requires -Version 7
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot/.."
$failures = 0
function Assert-That([bool]$IsTrue, [string]$What) {
    if (-not $IsTrue) { Write-Host "  FAILED: $What"; $script:failures++ }
}

'test: what runs on our runner is pinned'
$workflows = Get-Item .forgejo/workflows/windows.yml, .forgejo/workflows/release.yml
$uses = $workflows | Select-String '^\s*- uses: (.*)$'
Assert-That ($uses.Count -ge 3) 'the workflows use actions'
foreach ($use in $uses) { Assert-That ($use.Line -match '@[0-9a-f]{40} # v[0-9.]+$') "$($use.Line.Trim()) names a commit" }
foreach ($line in Get-Content .mise.toml | Where-Object { $_ -match '=' }) {
    Assert-That ($line -match '"\d+\.\d+\.\d+"$') "$line names one version"
}
Assert-That ((Get-Content -Raw scripts/ci-toolchain.ps1) -match 'choco install \S+ --version \$buildToolsVersion ') 'the build tools have a version'

'test: only the step that publishes has the token'
foreach ($workflow in $workflows) {
    foreach ($step in (Get-Content -Raw $workflow) -split '(?m)^      - ' | Where-Object { $_ -match '(?m)^\s+run: ' }) {
        $name = ($step -split "`r?`n")[0]
        $publishes = $step -match 'publish-release'
        Assert-That ($publishes -eq ($step -match 'secrets\.')) "$name names the token only to publish"
        if (-not $publishes) { Assert-That ($step -match 'run: (\|\s+)?\./scripts/(remove-token|ci-toolchain)\.ps1') "$name takes the token away first" }
    }
}
$script = [Management.Automation.Language.Parser]::ParseFile("$PWD/scripts/ci-toolchain.ps1", [ref]$null, [ref]$null)
$first = $script.EndBlock.Statements[0].Extent.Text
Assert-That ($first -eq '& "$PSScriptRoot/remove-token.ps1"') "ci-toolchain.ps1 takes the token away before all else, not after '$first'"
$names = 'GITHUB_TOKEN', 'FORGEJO_TOKEN', 'GITEA_TOKEN', 'ACTIONS_RUNTIME_TOKEN'
foreach ($name in $names) { Set-Item "env:$name" secret }
& scripts/remove-token.ps1
foreach ($name in $names) { Assert-That (-not (Test-Path "env:$name")) "$name is gone" }

if ($failures) { exit 1 }
'all passed'
