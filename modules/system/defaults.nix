{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.system.defaults;

  raw = mkOption {
    type = types.attrsOf (types.attrsOf types.anything);
    default = { };
    example = {
      "Software\\Example".Setting = 1;
    };
  };

  valuesOf =
    option: hive: needsAdmin:
    lib.concatLists (
      lib.mapAttrsToList (
        key:
        lib.mapAttrsToList (
          name: value:
          lib.nixWin.entry {
            kind = "registry";
            option = [ "system" "defaults" option key name ];
            inherit needsAdmin;
            value = {
              key = "${hive}\\${key}";
              inherit name value;
            };
          }
        )
      ) cfg.${option}
    );
in
{
  options.system.defaults = {
    explorer.showFileExtensions = mkOption {
      type = types.nullOr types.bool;
      default = null;
      description = "Whether File Explorer shows file name extensions.";
    };
    CustomUserPreferences = raw // {
      description = "Registry values below HKEY_CURRENT_USER, by key and name.";
    };
    CustomSystemPreferences = raw // {
      description = "Registry values below HKEY_LOCAL_MACHINE, by key and name.";
    };
  };

  config.nix-win.plan.entries =
    lib.optional (cfg.explorer.showFileExtensions != null) (
      lib.nixWin.entry {
        kind = "registry";
        option = [ "system" "defaults" "explorer" "showFileExtensions" ];
        value = {
          key = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
          name = "HideFileExt";
          value = if cfg.explorer.showFileExtensions then 0 else 1;
        };
      }
    )
    ++ valuesOf "CustomUserPreferences" "HKCU" false
    ++ valuesOf "CustomSystemPreferences" "HKLM" true;
}
