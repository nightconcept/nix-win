{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.taskbar;
in
{
  options.taskbar.pins = mkOption {
    type = types.nullOr (types.listOf types.str);
    default = null;
    description = "The apps pinned to the taskbar, in order. Null leaves the taskbar as it is.";
  };

  config.nix-win.plan.entries = lib.optional (cfg.pins != null) (
    lib.nixWin.entry {
      kind = "taskbar";
      option = [ "taskbar" "pins" ];
      # Windows reads the pins from a policy key.
      needsAdmin = true;
      value = { inherit (cfg) pins; };
    }
  );
}
