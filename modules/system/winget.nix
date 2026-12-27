{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  manager = import ../package-manager.nix {
    inherit lib;
    manager = "winget";
  };
  cfg = config.winget;
  versions = config.nix-win.versions.winget or { };

  package = types.submodule {
    options = {
      id = mkOption {
        type = types.str;
        description = "The package's winget id.";
      };
      source = mkOption {
        type = types.str;
        default = "winget";
        description = "The winget source. A package from `msstore` has no version to lock, and is the only kind that needs none in `nix-win.versionsFile`.";
      };
      selfUpdating = mkOption {
        type = types.bool;
        default = false;
        description = "Whether the app updates itself. A newer version than the locked one is then left alone. It needs a locked version all the same, to install when the app isn't there.";
      };
    };
  };
in
{
  options.winget = manager.options // {
    packages = mkOption {
      type = types.listOf (types.coercedTo types.str (id: { inherit id; }) package);
      default = [ ];
      description = "Packages to install, by their winget id, at the versions in `nix-win.versionsFile`.";
    };
    absent = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Packages to uninstall when they are there, by their winget id.";
    };
  };

  config.nix-win.plan =
    let
      plan = manager.plan {
        inherit cfg;
        list = "packages";
        apps = map (app: app // { version = versions.${app.id} or null; }) cfg.packages;
        settings = {
          inherit (cfg) absent;
          inherit (config.nix-win) versionsFile;
        };
      };
    in
    {
      inherit (plan) entries;
      notes =
        plan.notes
        ++ lib.optional (
          !cfg.enable && cfg.absent != [ ]
        ) "winget.absent does nothing, since winget.enable is false";
    };
}
