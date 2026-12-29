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
          Windows pins an app once for each number: one that you unpin by hand stays away until it
          changes. Windows 11 24H2 needs update KB5060829 for this, and 23H2 needs KB5060826. Without
          it, Microsoft says, the pins aren't applied at all.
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
      the full path of a `.lnk` or an `.exe`. While one of them isn't there, the pins stay as they are
      and a switch that would change them names it. Null leaves the taskbar as it is.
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
