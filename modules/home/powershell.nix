{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.programs.powershell;

  code =
    description:
    mkOption {
      type = types.lines;
      default = "";
      inherit description;
    };
in
{
  options.programs.powershell = {
    enable = lib.mkEnableOption "PowerShell, with a profile that nix-win owns whole";
    shellInit = code "PowerShell code for every session.";
    interactiveShellInit = code "PowerShell code for interactive sessions.";
    shellAliases = mkOption {
      type = types.attrsOf types.str;
      default = { };
      description = "Aliases, by name.";
    };
    functions = mkOption {
      type = types.attrsOf types.lines;
      default = { };
      description = "Functions, by name.";
    };
  };

  config.nix-win.plan.entries = lib.optional cfg.enable (
    lib.nixWin.entry {
      kind = "powershell";
      option = [ "programs" "powershell" "enable" ];
      value.profile = {
        inherit (cfg)
          shellInit
          interactiveShellInit
          shellAliases
          functions
          ;
      };
    }
  );
}
