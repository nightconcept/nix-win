{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.windows.optionalFeatures = mkOption {
    type = types.attrsOf types.bool;
    default = { };
    description = "Whether each Windows optional feature is on, by its name.";
  };

  config.nix-win.plan.entries = lib.mapAttrsToList (
    name: enable:
    lib.nixWin.entry {
      kind = "optionalFeature";
      option = [ "windows" "optionalFeatures" name ];
      needsAdmin = true;
      value = { inherit name enable; };
    }
  ) config.windows.optionalFeatures;
}
