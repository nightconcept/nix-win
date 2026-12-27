{ lib, manager }:
let
  inherit (lib) mkOption types;
in
{
  options = {
    enable = lib.mkEnableOption "apps from ${manager}";
    onActivation.cleanup = mkOption {
      type = types.enum [
        "none"
        "uninstall"
        "zap"
      ];
      default = "none";
      description = "What happens to ${manager} apps that aren't declared.";
    };
  };

  # One entry for the manager itself, which cleanup needs, and one for each app.
  entries =
    {
      cfg,
      list,
      settings ? { },
    }:
    lib.optionals cfg.enable (
      [
        (lib.nixWin.entry {
          kind = manager;
          option = [ manager "enable" ];
          value = {
            settings = {
              inherit (cfg.onActivation) cleanup;
            }
            // settings;
          };
        })
      ]
      ++ map (
        app:
        lib.nixWin.entry {
          kind = manager;
          option = [ manager list ];
          value = { inherit app; };
        }
      ) cfg.${list}
    );
}
