{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.shell;
in
{
  options.shell.fileManager = mkOption {
    type = types.nullOr types.str;
    default = null;
    description = "The full path of the program that opens folders. Null leaves them to File Explorer.";
  };

  config.nix-win.plan.entries = lib.optional (cfg.fileManager != null) (
    lib.nixWin.entry {
      kind = "fileManager";
      option = [ "shell" "fileManager" ];
      value.program = cfg.fileManager;
    }
  );
}
