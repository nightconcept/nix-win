{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.environment;
in
{
  options.environment = {
    variables = mkOption {
      type = types.attrsOf (types.nullOr types.str);
      default = { };
      description = "Environment variables for every user of this PC.";
    };
    systemPath = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Folders on the Path of every user of this PC.";
    };
  };

  config.nix-win.plan.entries =
    lib.mapAttrsToList (
      name: value:
      lib.nixWin.entry {
        kind = "machineVariable";
        option = [ "environment" "variables" name ];
        needsAdmin = true;
        value = { inherit name value; };
      }
    ) (lib.filterAttrs (_: value: value != null) cfg.variables)
    ++ map (
      entry:
      lib.nixWin.entry {
        kind = "machinePathEntry";
        option = [ "environment" "systemPath" ];
        needsAdmin = true;
        value = { inherit entry; };
      }
    ) cfg.systemPath;
}
