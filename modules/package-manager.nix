{
  lib,
  manager,
  cleanups ? [
    "none"
    "uninstall"
  ],
}:
let
  inherit (lib) mkOption types;
in
{
  options = {
    enable = lib.mkEnableOption "apps from ${manager}";
    onActivation.cleanup = mkOption {
      type = types.enum cleanups;
      default = "none";
      description = "What happens to ${manager} apps that aren't declared.";
    };
  };

  # `apps` are the values for the option `list`, and `settings` what the manager gets besides them.
  plan =
    {
      cfg,
      list,
      apps ? cfg.${list},
      settings ? { },
    }:
    {
      entries = lib.optionals cfg.enable (
        [
          # Cleanup has work to do even when no app is declared.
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
        ) apps
      );

      notes = lib.optional (
        !cfg.enable && cfg.${list} != [ ]
      ) "${manager}.${list} does nothing, since ${manager}.enable is false";
    };
}
