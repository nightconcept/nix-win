# What Home Manager's modules do for its other shells, for PowerShell.
{ config, lib, ... }:
let
  integration =
    default:
    lib.mkOption {
      type = lib.types.bool;
      inherit default;
      example = false;
      description = "Whether to enable PowerShell integration.";
    };
  forProgram.enablePowerShellIntegration = integration config.home.shell.enablePowerShellIntegration;

  inherit (config.programs) mise starship zoxide;
in
{
  options = {
    home.shell.enablePowerShellIntegration = integration config.home.shell.enableShellIntegration;
    programs = {
      mise = forProgram;
      starship = forProgram;
      zoxide = forProgram;
    };
  };

  # Starship replaces the prompt. The hooks of mise and zoxide wrap the one they find, so they
  # come after it, and zoxide asks to be last.
  config.programs.powershell.hooks = lib.mkMerge [
    (lib.mkIf (starship.enable && starship.enablePowerShellIntegration) (
      lib.mkOrder 1900 [
        ''
          if ($env:TERM -notin 'dumb', 'linux') {
              Invoke-Expression (& starship init powershell --print-full-init | Out-String)
          }
        ''
      ]
    ))
    (lib.mkIf (mise.enable && mise.enablePowerShellIntegration && mise.package != null) (
      lib.mkOrder 1950 [
        ''
          & mise activate pwsh | Out-String | Invoke-Expression
        ''
      ]
    ))
    (lib.mkIf (zoxide.enable && zoxide.enablePowerShellIntegration) (
      lib.mkOrder 2000 [
        ''
          Invoke-Expression (& zoxide init powershell ${lib.concatStringsSep " " zoxide.options} | Out-String)
        ''
      ]
    ))
  ];
}
