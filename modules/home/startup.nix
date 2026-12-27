{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.startup = mkOption {
    default = { };
    description = "Startup entries, by name.";
    type = types.attrsOf (
      types.submodule {
        options = {
          enable = mkOption {
            type = types.bool;
            default = true;
            description = "Whether Windows runs the entry at sign-in.";
          };
          command = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "The command line. Null leaves an entry that is there as it is.";
          };
        };
      }
    );
  };

  config.nix-win.plan.entries = lib.mapAttrsToList (
    name: item:
    lib.nixWin.entry {
      kind = "startup";
      option = [ "startup" name ];
      value = {
        inherit name;
        inherit (item) enable command;
      };
    }
  ) config.startup;
}
