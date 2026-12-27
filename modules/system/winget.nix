{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  manager = import ../package-manager.nix {
    inherit lib;
    manager = "winget";
  };
in
{
  options.winget = manager.options // {
    packages = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Packages to install, by their winget name.";
    };
  };

  config.nix-win.plan.entries = manager.entries {
    cfg = config.winget;
    list = "packages";
  };
}
