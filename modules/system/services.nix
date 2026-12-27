{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.services = mkOption {
    default = { };
    description = "Windows services, by their short name.";
    type = types.attrsOf (
      types.submodule {
        options.startupType = mkOption {
          type = types.enum [
            "automatic"
            "automaticDelayedStart"
            "manual"
            "disabled"
          ];
          description = "When Windows starts the service.";
        };
      }
    );
  };

  config.nix-win.plan.entries = lib.mapAttrsToList (
    name: service:
    lib.nixWin.entry {
      kind = "service";
      option = [ "services" name ];
      needsAdmin = true;
      value = {
        inherit name;
        inherit (service) startupType;
      };
    }
  ) config.services;
}
