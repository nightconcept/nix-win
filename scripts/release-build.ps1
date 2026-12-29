<#
Builds the files of a release: win-rebuild.exe, the nova-nix that it needs, install.ps1 with the version and
hash of that win-rebuild, and SHA256SUMS. Prints the folder. With a tag, the version has to be the tag's.
#>
#requires -Version 7
param([string]$Tag)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$repo = Split-Path $PSScriptRoot
Set-Location $repo

$metadata = cargo metadata --no-deps --locked --format-version 1 | ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -EQ win-rebuild).version
if ($Tag -and $Tag -cne "v$version") { throw "The tag is $Tag, but Cargo.toml has the version $version." }

# Panic messages name source files. Without this, they would show the folders of the PC that built them.
$profileFolder = [Environment]::GetFolderPath('UserProfile')
$cargo = $env:CARGO_HOME ?? "$profileFolder\.cargo"
$rustup = $env:RUSTUP_HOME ?? "$profileFolder\.rustup"
$env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$profileFolder=home", "--remap-path-prefix=$cargo=cargo",
    "--remap-path-prefix=$rustup=rustup", "--remap-path-prefix=$repo=nix-win" -join [char]0x1f
cargo build --release --locked --package win-rebuild

$folder = Join-Path $metadata.target_directory 'dist'
if (Test-Path $folder) { Remove-Item $folder -Recurse }
$null = New-Item -ItemType Directory $folder
$program = Join-Path $folder 'win-rebuild.exe'
Copy-Item (Join-Path $metadata.target_directory 'release\win-rebuild.exe') $program
$said = & $program --version
if ($said -cne "win-rebuild $version") { throw "win-rebuild.exe says '$said', not version $version." }
$text = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($program))
foreach ($private in $profileFolder, $cargo, $rustup, $repo) {
    if ($text.Contains($private, 'OrdinalIgnoreCase')) { throw "win-rebuild.exe has the path $private in it." }
}

# The same pin that win-rebuild has.
$nova = Get-Content -Raw crates/nix-win-core/src/nova.rs
$pin = @{}
foreach ($name in 'VERSION', 'URL', 'SHA256') {
    if ($nova -notmatch "const ${name}: &str =\s*`"([^`"]+)`"") { throw "nova.rs has no $name." }
    $pin[$name] = $Matches[1]
}
$zip = Join-Path $folder "nova-nix-$($pin.VERSION)-windows-x64.zip"
Invoke-WebRequest $pin.URL -OutFile $zip
$found = (Get-FileHash $zip).Hash.ToLower()
if ($found -ne $pin.SHA256) { throw "The nova-nix download isn't the pinned one: $found, not $($pin.SHA256)." }

$sha256 = (Get-FileHash $program).Hash.ToLower()
$install = Get-Content -Raw install.ps1
foreach ($line in @("`$WinRebuildVersion = ''", "`$WinRebuildVersion = '$version'"), @("`$WinRebuildSha256 = ''", "`$WinRebuildSha256 = '$sha256'")) {
    if ($install.Split($line[0]).Count -ne 2) { throw "install.ps1 doesn't have the line $($line[0]) once." }
    $install = $install.Replace($line[0], $line[1])
}
[IO.File]::WriteAllText("$folder\install.ps1", $install)

$files = Get-ChildItem $folder | Sort-Object Name
$sums = $files | ForEach-Object { "$((Get-FileHash $_).Hash.ToLower())  $($_.Name)`n" }
[IO.File]::WriteAllText("$folder\SHA256SUMS", -join $sums)
$files | ForEach-Object { '{0,8:n1} MB  {1}' -f ($_.Length / 1MB), $_.Name }
"built with $(rustc --version)"
$folder
