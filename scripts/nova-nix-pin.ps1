# Gives VERSION, URL and SHA256 of the nova-nix that win-rebuild downloads, and the name of its zip in a release.
#requires -Version 7
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$source = Get-Content -Raw "$PSScriptRoot/../crates/nix-win-core/src/nova.rs"
$pin = @{}
foreach ($name in 'VERSION', 'URL', 'SHA256') {
    if ($source -notmatch "const ${name}: &str =\s*`"([^`"]+)`"") { throw "nova.rs has no $name." }
    $pin[$name] = $Matches[1]
}
$pin.Zip = "nova-nix-$($pin.VERSION)-windows-x64.zip"
$pin
