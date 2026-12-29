{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.taskbar;

  pin = types.submodule {
    options = {
      target = mkOption {
        type = types.str;
        description = "The app, as in a pin that is only a text.";
      };
      generation = mkOption {
        type = types.ints.positive;
        default = 1;
        description = ''
          Windows pins an app once: one that you unpin by hand stays away until this number changes.
        '';
      };
    };
  };
in
{
  options.taskbar.pins = mkOption {
    # A text first: the type of a submodule takes any path on Windows as a module.
    type = types.nullOr (types.listOf (types.either types.str pin));
    default = null;
    example = [
      "308046B0AF4A39CB"
      {
        target = "%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Arke.lnk";
        generation = 2;
      }
    ];
    description = ''
      The apps pinned to the taskbar, in order. Each is an app ID, as `Get-StartApps` lists them, or
      the full path of a `.lnk` or an `.exe`. Null leaves the taskbar as it is.
    '';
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
