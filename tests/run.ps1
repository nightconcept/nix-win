<#
Tests install.ps1 in Windows PowerShell and in PowerShell 7.
Only Windows PowerShell can build the stand-ins for win-rebuild.exe, so this runs there.
#>
$ErrorActionPreference = 'Stop'
$folder = Join-Path ([IO.Path]::GetTempPath()) "nix-win-stand-ins-$(Get-Random)"
$null = New-Item -ItemType Directory $folder
$failed = $false
try {
    foreach ($version in '0.1.0', '0.2.0', '0.3.0') {
        Add-Type -OutputType ConsoleApplication -OutputAssembly "$folder\$version.exe" -TypeDefinition @"
[assembly: System.Reflection.AssemblyInformationalVersion("$version")]
public static class Program {
    public static int Main(string[] args) {
        if (args[0] == "wait") System.Threading.Thread.Sleep(60000);
        string pc = System.Environment.GetEnvironmentVariable("STAND_IN");
        System.IO.File.AppendAllText(pc + "\\log.txt", "win-rebuild " + string.Join(" ", args) + "\r\n");
        return System.IO.File.Exists(pc + "\\fail-" + args[0]) ? 1 : 0;
    }
}
"@
    }
    $runs = foreach ($shell in 'powershell.exe', 'pwsh.exe') {
        $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSScriptRoot\install.ps1`" -WinRebuilds `"$folder`""
        $run = Start-Process $shell $arguments -PassThru -NoNewWindow -RedirectStandardOutput "$folder\$shell.txt" -RedirectStandardError "$folder\$shell.errors.txt"
        # Without a look at its handle, the exit code is lost.
        $null = $run.Handle
        @{ Process = $run; Shell = $shell }
    }
    foreach ($run in $runs) {
        $run.Process.WaitForExit()
        Get-Content "$folder\$($run.Shell).txt", "$folder\$($run.Shell).errors.txt"
        if ($run.Process.ExitCode) { $failed = $true }
    }
} finally {
    Remove-Item $folder -Recurse -Force
}
if ($failed) { exit 1 }
