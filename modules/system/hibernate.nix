{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.power.hibernate;
in
{
  options.power.hibernate = mkOption {
    type = types.nullOr types.bool;
    default = null;
    description = "Whether this PC can hibernate. Null leaves it as it is.";
  };

  config.nix-win.plan.entries = lib.optional (cfg != null) (
    lib.nixWin.entry {
      kind = "hibernate";
      option = [ "power" "hibernate" ];
      needsAdmin = true;
      value.enable = cfg;
    }
  );
}
