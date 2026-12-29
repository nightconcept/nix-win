<#
Publishes the files that release-build.ps1 made as the release of a tag on the forge. For the release workflow.

The release is a draft until every file is there. One that a failed run left is deleted first, and one that is
published is never replaced. The token is in FORGE_TOKEN.
#>
#requires -Version 7
param(
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][string]$Folder,
    [string]$Server = $env:GITHUB_SERVER_URL,
    [string]$Repository = $env:GITHUB_REPOSITORY
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$releases = "$Server/api/v1/repos/$Repository/releases"
$headers = @{ Authorization = "token $env:FORGE_TOKEN" }

function Assert-Complete([string[]]$Names, [string]$Where) {
    $wrong = Compare-Object $wanted $Names -CaseSensitive | ForEach-Object {
        "$($_.InputObject) $(if ($_.SideIndicator -eq '<=') { 'is missing' } else { 'is one too many' })"
    }
    if ($wrong) { throw "$Where doesn't have exactly the files of a release: $($wrong -join ', ')." }
}

$wanted = 'install.ps1', 'win-rebuild.exe', (& "$PSScriptRoot/nova-nix-pin.ps1").Zip
$lines = @(Get-Content (Join-Path $Folder 'SHA256SUMS') | ForEach-Object { , ($_ -split '  ', 2) })
Assert-Complete ($lines | ForEach-Object { $_[-1] }) 'SHA256SUMS'
$files = Get-ChildItem $Folder -Force | Sort-Object Name
Assert-Complete ($files.Name -cne 'SHA256SUMS') $Folder
$sums = @{}
foreach ($line in $lines) { $sums[$line[1]] = $line[0] }
foreach ($name in $wanted) {
    if ((Get-FileHash (Join-Path $Folder $name)).Hash -ne $sums[$name]) { throw "$name doesn't have the hash in SHA256SUMS." }
}

$page = 1
$same = while ($true) {
    $listed = @(Invoke-RestMethod "${releases}?limit=50&page=$page" -Headers $headers | ForEach-Object { $_ })
    $listed | Where-Object tag_name -CEQ $Tag
    if ($listed.Count -lt 50) { break }
    $page++
}
if ($same | Where-Object { -not $_.draft }) { throw "$Tag is published already. Make a new version instead." }
foreach ($draft in $same) { $null = Invoke-RestMethod "$releases/$($draft.id)" -Method Delete -Headers $headers }

$body = @"
To set up a PC or to update win-rebuild, download ``install.ps1`` and follow
[Getting started]($Server/$Repository/src/tag/$Tag/docs/getting-started.md).

SHA-256 of ``install.ps1``: ``$($sums['install.ps1'])``

win-rebuild downloads nova-nix by itself. Its zip is here too, unchanged, in case its own release goes away.
"@
$new = @{ tag_name = $Tag; name = "nix-win $Tag"; draft = $true; body = $body } | ConvertTo-Json
$release = Invoke-RestMethod $releases -Method Post -Headers $headers -Body $new -ContentType 'application/json; charset=utf-8'
try {
    foreach ($file in $files) {
        $url = "$releases/$($release.id)/assets?name=$([Uri]::EscapeDataString($file.Name))"
        $null = Invoke-RestMethod $url -Method Post -Headers $headers -Form @{ attachment = $file }
        "uploaded $($file.Name)"
    }
    $null = Invoke-RestMethod "$releases/$($release.id)" -Method Patch -Headers $headers -Body '{"draft":false}' -ContentType application/json
} catch {
    # If only the answer to the last request was lost, the release is out and stays.
    $left = Invoke-RestMethod "$releases/$($release.id)" -Headers $headers -ErrorAction SilentlyContinue
    if ($left -and $left.draft) { $null = Invoke-RestMethod "$releases/$($release.id)" -Method Delete -Headers $headers }
    throw
}
"published $Server/$Repository/releases/tag/$Tag"
