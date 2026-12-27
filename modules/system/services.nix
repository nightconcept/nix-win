{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.services = mkOption {
    default = { };
    description = "Windows services, by their short name. One that this PC doesn't have is left out.";
    type = types.attrsOf (
      types.submodule {
        options = {
          startupType = mkOption {
            type = types.enum [
              "automatic"
              "automaticDelayedStart"
              "manual"
              "disabled"
            ];
            description = "When Windows starts the service.";
          };
          running = mkOption {
            type = types.nullOr types.bool;
            default = null;
            description = "Whether a switch starts or stops it. Null leaves it as it is.";
          };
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
      value = lib.filterAttrs (_: value: value != null) {
        inherit name;
        inherit (service) startupType running;
      };
    }
  ) config.services;
}
