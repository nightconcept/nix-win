{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.windows.activation = mkOption {
    type = types.attrsOf types.lines;
    default = { };
    description = "PowerShell to run as the user at the end of a switch, by name.";
  };

  config.nix-win.plan.entries = lib.mapAttrsToList (
    name: text:
    lib.nixWin.entry {
      kind = "activationScript";
      option = [ "windows" "activation" name ];
      value = { inherit name text; admin = false; };
    }
  ) config.windows.activation;
}
