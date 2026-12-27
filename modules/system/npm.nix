{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  manager = import ../package-manager.nix {
    inherit lib;
    manager = "npm";
  };
in
{
  options.npm = manager.options // {
    packages = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Packages to install, by their npm name.";
    };
  };

  config.nix-win.plan.entries = manager.entries {
    cfg = config.npm;
    list = "packages";
  };
}
