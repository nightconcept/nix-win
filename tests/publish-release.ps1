#requires -Version 7
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$folder = Join-Path ([IO.Path]::GetTempPath()) "nix-win-publish-$(Get-Random)"
$null = New-Item -ItemType Directory $folder
$zip = (& "$PSScriptRoot\..\scripts\nova-nix-pin.ps1").Zip
[IO.File]::WriteAllText("$folder\win-rebuild.exe", 'program')
[IO.File]::WriteAllText("$folder\install.ps1", 'script')
[IO.File]::WriteAllText("$folder\$zip", 'nova-nix')
function Write-Sums([string[]]$Names) {
    $sums = $Names | ForEach-Object { "$((Get-FileHash "$folder\$_").Hash.ToLower())  $_`n" }
    [IO.File]::WriteAllText("$folder\SHA256SUMS", -join $sums)
}
Write-Sums install.ps1, $zip, win-rebuild.exe

$probe = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$probe.Start()
$port = $probe.LocalEndpoint.Port
$probe.Stop()
$forge = [hashtable]::Synchronized(@{ Releases = @(); Requests = @(); Fails = ''; Uploads = @{} })
$listener = [Net.HttpListener]::new()
$listener.Prefixes.Add("http://localhost:$port/")
$listener.Start()
$server = Start-ThreadJob {
    $forge, $listener = $using:forge, $using:listener
    while ($listener.IsListening) {
        try { $context = $listener.GetContext() } catch { return }
        $request, $response = $context.Request, $context.Response
        $path = $request.Url.AbsolutePath -replace '^/api/v1/repos/me/nix-win/releases', ''
        $what = "$($request.HttpMethod) $path$(if ($path -like '*assets') { $request.Url.Query })"
        $reader = [IO.StreamReader]::new($request.InputStream)
        $body = $reader.ReadToEnd()
        $forge.Requests += $what
        $answer = $null
        if ($request.Headers['Authorization'] -ne 'token secret') { $response.StatusCode = 401 }
        elseif ($what -eq $forge.Fails) { $response.StatusCode = 500 }
        elseif ($what -eq 'GET ') {
            $page = [int]$request.QueryString['page']
            $answer = ConvertTo-Json -InputObject @($forge.Releases | Select-Object -Skip (50 * ($page - 1)) -First 50)
        } elseif ($what -eq 'POST ') {
            $sent = $body | ConvertFrom-Json
            $release = @{ id = 7; tag_name = $sent.tag_name; draft = $sent.draft }
            $forge.Releases += $release
            $answer = ConvertTo-Json $release
        } elseif ($what -like 'POST /7/assets*') { $forge.Uploads[$request.QueryString['name']] = $body }
        elseif ($what -eq 'PATCH /7') { ($forge.Releases | Where-Object id -EQ 7).draft = ($body | ConvertFrom-Json).draft }
        elseif ($what -eq 'GET /7') { $answer = ConvertTo-Json ($forge.Releases | Where-Object id -EQ 7) }
        elseif ($what -like 'DELETE /*') { $forge.Releases = @($forge.Releases | Where-Object id -NE ([int]$path.Substring(1))) }
        else { $response.StatusCode = 404 }
        if ($answer) {
            $bytes = [Text.Encoding]::UTF8.GetBytes($answer)
            $response.ContentType = 'application/json'
            $response.OutputStream.Write($bytes)
        }
        $response.Close()
    }
}
$failures = 0
function Assert-That([bool]$IsTrue, [string]$What) {
    if (-not $IsTrue) { Write-Host "  FAILED: $What`n    $($forge.Requests -join "`n    ")"; $script:failures++ }
}
function Publish([array]$Releases, [string]$Fails = '') {
    $forge.Releases, $forge.Requests, $forge.Fails, $forge.Uploads = $Releases, @(), $Fails, @{}
    try {
        $null = & "$PSScriptRoot\..\scripts\publish-release.ps1" -Tag v1.0.0 -Folder $folder -Server "http://localhost:$port" -Repository me/nix-win
        ''
    } catch { "$_" }
}

$token = $env:FORGE_TOKEN
$env:FORGE_TOKEN = 'secret'
try {
    $others = 1..50 | ForEach-Object { @{ id = 100 + $_; tag_name = "v0.0.$_"; draft = $false } }
    'test: a release is published with every file, and the draft of a failed run goes'
    $said = Publish @($others + @{ id = 3; tag_name = 'v1.0.0'; draft = $true })
    Assert-That ($said -eq '') "it works, not '$said'"
    Assert-That (($forge.Uploads.Keys | Sort-Object) -join ' ' -eq "install.ps1 $zip SHA256SUMS win-rebuild.exe") 'every file is uploaded'
    Assert-That ($forge.Uploads['win-rebuild.exe'] -match "(?m)^program\r?$") 'with its contents'
    Assert-That ($forge.Requests[-1] -eq 'PATCH /7') 'it is published last'
    $mine = @($forge.Releases | Where-Object tag_name -EQ v1.0.0)
    Assert-That ($mine.Count -eq 1 -and $mine[0].id -eq 7 -and -not $mine[0].draft) 'only the new one is there'
    Assert-That ($forge.Releases.Count -eq 51) 'the other releases stay'

    'test: a published release stays as it is'
    $said = Publish @($others + @{ id = 3; tag_name = 'v1.0.0'; draft = $false })
    Assert-That ($said -like '*published already*') "it is refused, not '$said'"
    Assert-That (-not ($forge.Requests -notlike 'GET *')) 'nothing is changed'

    'test: a run that fails leaves no draft'
    $said = Publish @() 'POST /7/assets?name=win-rebuild.exe'
    Assert-That ($said -ne '') 'it fails'
    Assert-That ($forge.Releases.Count -eq 0) 'the draft is gone'

    'test: a release without exactly its files is not published'
    $refused = {
        param([string]$Says)
        $said = Publish @()
        Assert-That ($said -like "*$Says*") "it says '$Says', not '$said'"
        Assert-That ($forge.Requests.Count -eq 0) 'the forge is not asked'
    }
    Write-Sums install.ps1, win-rebuild.exe
    & $refused "SHA256SUMS doesn't have exactly the files of a release: $zip is missing"
    Move-Item "$folder\$zip" "$folder.zip"
    & $refused "$zip is missing"
    Move-Item "$folder.zip" "$folder\$zip"
    Write-Sums install.ps1, $zip, win-rebuild.exe
    Move-Item "$folder\win-rebuild.exe" "$folder.exe"
    & $refused "$folder doesn't have exactly the files of a release: win-rebuild.exe is missing"
    Move-Item "$folder.exe" "$folder\win-rebuild.exe"
    [IO.File]::WriteAllText("$folder\notes.txt", 'mine')
    & $refused 'notes.txt is one too many'
    Remove-Item "$folder\notes.txt"

    'test: a changed file is not published'
    Add-Content "$folder\win-rebuild.exe" 'more'
    $said = Publish @()
    Assert-That ($said -like "win-rebuild.exe doesn't have the hash*") "it is refused, not '$said'"
    Assert-That ($forge.Requests.Count -eq 0) 'the forge is not asked'
} finally {
    $env:FORGE_TOKEN = $token
    $listener.Stop()
    $null = Wait-Job $server -Timeout 5
    Remove-Item $folder -Recurse
}
if ($failures) { exit 1 }
'all passed'
