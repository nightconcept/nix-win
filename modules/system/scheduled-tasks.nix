{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  withoutNull = lib.filterAttrs (_: value: value != null);

  optional =
    type: description:
    mkOption {
      type = types.nullOr type;
      default = null;
      inherit description;
    };

  trigger = types.submodule {
    options = {
      type = mkOption {
        type = types.enum [
          "logon"
          "daily"
          "weekly"
          "every"
        ];
        description = "When the user signs in, each day, on some days of the week, or every so many minutes.";
      };
      at = optional types.str "The time for `daily` and `weekly`, as `HH:MM`.";
      days = optional (types.listOf types.str) "The days for `weekly`, such as `monday`, in their order.";
      minutes = optional types.ints.positive "How many minutes for `every`.";
    };
  };

  definition = task: {
    inherit (task)
      program
      arguments
      workingDirectory
      description
      runLevel
      ;
    triggers = map withoutNull task.triggers;
  };
in
{
  options.scheduledTasks = mkOption {
    default = { };
    description = ''
      Scheduled tasks, by their path, such as `\Microsoft\Windows\Example`. With `program`, nix-win
      makes the task and owns it. Without, it only turns one on or off that is there already.
    '';
    type = types.attrsOf (
      types.submodule {
        options = {
          enable = mkOption {
            type = types.bool;
            default = true;
            description = "Whether the task is enabled.";
          };
          program = optional types.str "The program that the task starts, as you.";
          arguments = optional types.str "Its arguments, in one string.";
          workingDirectory = optional types.str "The folder it starts in.";
          description = optional types.str "What the Task Scheduler shows about the task.";
          runLevel = mkOption {
            type = types.enum [
              "user"
              "highest"
            ];
            default = "user";
            description = "Your normal rights, or your highest: as administrator, without a prompt.";
          };
          triggers = mkOption {
            type = types.listOf trigger;
            default = [ ];
            example = [ { type = "logon"; } ];
            description = "When the task starts.";
          };
        };
      }
    );
  };

  config.nix-win.plan = {
    entries = lib.mapAttrsToList (
      path: task:
      lib.nixWin.entry {
        kind = "scheduledTask";
        option = [ "scheduledTasks" path ];
        needsAdmin = true;
        value = {
          inherit path;
          inherit (task) enable;
        }
        // lib.optionalAttrs (task.program != null) { create = withoutNull (definition task); };
      }
    ) config.scheduledTasks;

    errors = lib.concatLists (
      lib.mapAttrsToList (
        path: task:
        let
          given = lib.attrNames (
            lib.filterAttrs (_: value: value != null && value != [ ] && value != "user") (
              removeAttrs (definition task) [ "program" ]
            )
          );
        in
        lib.optional (task.program == null && given != [ ])
          "scheduledTasks.\"${path}\" sets ${lib.concatStringsSep ", " given} and no program"
      ) config.scheduledTasks
    );
  };
}
