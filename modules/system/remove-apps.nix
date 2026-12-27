{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.windows.removeApps = mkOption {
    type = types.listOf types.str;
    default = [ ];
    description = "Store apps to remove, by package name.";
  };

  config.nix-win.plan.entries = map (
    name:
    lib.nixWin.entry {
      kind = "removeApp";
      option = [ "windows" "removeApps" ];
      value = { inherit name; };
    }
  ) config.windows.removeApps;
}
