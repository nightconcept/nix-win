{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.startup = mkOption {
    default = { };
    example = {
      Steam.enable = false;
      Updater = {
        enable = false;
        from = "hklm32";
      };
      Arke.command = "\"C:\\Users\\me\\scoop\\apps\\arke\\current\\arke.exe\" --background";
    };
    description = ''
      What starts when you sign in, by the name that it has in the registry. With `command`, nix-win
      makes the entry and owns it. Without, it only turns one on or off, as Task Manager does.
    '';
    type = types.attrsOf (
      types.submodule {
        options = {
          enable = mkOption {
            type = types.bool;
            default = true;
            description = "Whether Windows runs the entry at sign-in.";
          };
          command = mkOption {
            type = types.nullOr types.str;
            default = null;
            description = "The command line, for an entry of your own. Null leaves the one that is there.";
          };
          from = mkOption {
            type = types.enum [
              "hkcu"
              "hklm"
              "hklm32"
            ];
            default = "hkcu";
            description = ''
              Where the entry stands: your own `Run` key, or that of every user for 64-bit or 32-bit
              programs. The last two need an administrator, and take no `command`.
            '';
          };
        };
      }
    );
  };

  config.nix-win.plan.entries = lib.mapAttrsToList (
    name: item:
    lib.nixWin.entry {
      kind = "startup";
      option = [ "startup" name ];
      needsAdmin = item.from != "hkcu";
      value = {
        inherit name;
        inherit (item) enable command from;
      };
    }
  ) config.startup;
}
