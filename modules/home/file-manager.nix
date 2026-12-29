{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.shell;
in
{
  options.shell.fileManager = mkOption {
    type = types.nullOr types.str;
    default = null;
    description = ''
      The full path of the program that opens folders. Null leaves them to what opened them before
      nix-win, which is File Explorer on a new PC. While the program isn't there, folders open in that
      too. Arke also takes them itself while "Open folders in Arke" is on in its own settings.
    '';
  };

  config.nix-win.plan.entries = lib.optional (cfg.fileManager != null) (
    lib.nixWin.entry {
      kind = "fileManager";
      option = [ "shell" "fileManager" ];
      value.program = cfg.fileManager;
    }
  );
}
