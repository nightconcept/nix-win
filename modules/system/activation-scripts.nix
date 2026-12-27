{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.system.activationScripts = mkOption {
    default = { };
    description = "PowerShell to run as administrator at the end of a switch, by name.";
    type = types.attrsOf (
      types.submodule {
        options.text = mkOption {
          type = types.lines;
          default = "";
          description = "The PowerShell code.";
        };
      }
    );
  };

  config.nix-win.plan.entries = lib.mapAttrsToList (
    name: script:
    lib.nixWin.entry {
      kind = "activationScript";
      option = [ "system" "activationScripts" name ];
      needsAdmin = true;
      value = {
        inherit name;
        inherit (script) text;
        admin = true;
      };
    }
  ) (lib.filterAttrs (_: script: script.text != "") config.system.activationScripts);
}
