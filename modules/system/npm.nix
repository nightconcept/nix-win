{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  manager = import ../package-manager.nix {
    inherit lib;
    manager = "npm";
  };
  cfg = config.npm;
  versions = config.nix-win.versions.npm or { };
in
{
  options.npm = manager.options // {
    packages = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Packages to install, by their npm name, at the versions in `nix-win.versionsFile`.";
    };
  };

  config.nix-win.plan = manager.plan {
    inherit cfg;
    list = "packages";
    apps = map (name: {
      inherit name;
      version = versions.${name} or null;
    }) cfg.packages;
    settings = { inherit (config.nix-win) versionsFile; };
  };
}
