{ config, lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.scheduledTasks = mkOption {
    default = { };
    description = "Scheduled tasks, by their path, such as `\\Microsoft\\Windows\\Example`.";
    type = types.attrsOf (
      types.submodule {
        options.enable = mkOption {
          type = types.bool;
          description = "Whether the task is enabled.";
        };
      }
    );
  };

  config.nix-win.plan.entries = lib.mapAttrsToList (
    path: task:
    lib.nixWin.entry {
      kind = "scheduledTask";
      option = [ "scheduledTasks" path ];
      needsAdmin = true;
      value = {
        inherit path;
        inherit (task) enable;
      };
    }
  ) config.scheduledTasks;
}
