{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  windowsPath = lib.replaceStrings [ "/" ] [ "\\" ];
  menu = "${config.home.homeDirectory}/AppData/Roaming/Microsoft/Windows/Start Menu/Programs";
in
{
  options.startMenu.shortcuts = mkOption {
    default = { };
    example = {
      Arke = {
        target = "C:/Users/me/scoop/apps/arke/current/arke.exe";
        appId = "Koimsurai.Arke.7c2e6790a9f90911";
      };
    };
    description = ''
      Shortcuts in your Start menu, by name. Scoop makes one for each app that has it in its manifest,
      in the folder `Scoop Apps`; these stand beside that folder, also when the Start menu isn't in its
      usual place.
    '';
    type = types.attrsOf (
      types.submodule {
        options = {
          target = mkOption {
            type = types.str;
            description = "The full path of what it opens.";
          };
          appId = mkOption {
            type = types.str;
            default = "";
            description = ''
              The AppUserModelID of the program's windows, if it sets one itself. A pin of this
              shortcut and those windows then share one button on the taskbar.
            '';
          };
        };
      }
    );
  };

  config.nix-win.plan = {
    entries = lib.mapAttrsToList (
      name: shortcut:
      lib.nixWin.entry {
        kind = "shortcut";
        option = [ "startMenu" "shortcuts" name ];
        value = {
          path = windowsPath "${menu}/${name}.lnk";
          link = { inherit (shortcut) target appId; };
        };
      }
    ) config.startMenu.shortcuts;

    errors = map (name: "startMenu.shortcuts.\"${name}\" is not a name for a shortcut") (
      lib.filter (name: builtins.match "[^/\\\\:*?\"<>|]+" name == null) (
        lib.attrNames config.startMenu.shortcuts
      )
    );
  };
}
