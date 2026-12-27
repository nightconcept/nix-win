{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  manager = import ../package-manager.nix {
    inherit lib;
    manager = "scoop";
  };
  cfg = config.scoop;

  app = types.submodule {
    options = {
      name = mkOption {
        type = types.str;
        description = "The bucket and the app, such as `main/ripgrep`.";
      };
      hold = mkOption {
        type = types.bool;
        default = false;
        description = "Whether to keep the installed version.";
      };
    };
  };
in
{
  options.scoop = manager.options // {
    buckets = mkOption {
      type = types.attrsOf types.raw;
      default = { };
      description = "Buckets by name, each a `flake = false` input.";
    };
    apps = mkOption {
      type = types.listOf (types.coercedTo types.str (name: { inherit name; }) app);
      default = [ ];
      description = "Apps to install, such as `main/ripgrep`.";
    };
    names = mkOption {
      type = types.attrsOf types.str;
      default = { };
      description = "Scoop apps for nixpkgs packages, by the package's name; added to nix-win's own map.";
    };
    keepData = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Apps whose data `zap` leaves alone.";
    };
  };

  config.nix-win.plan.entries = manager.entries {
    inherit cfg;
    list = "apps";
    settings = {
      inherit (cfg) names keepData;
      buckets = lib.mapAttrs (_: toString) cfg.buckets;
    };
  };
}
