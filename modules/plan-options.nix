{ lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options.nix-win.plan = {
    entries = mkOption {
      type = types.listOf types.raw;
      default = [ ];
      internal = true;
      description = "The entries of the plan, each made with `lib.nixWin.entry`.";
    };
    notes = mkOption {
      type = types.listOf types.str;
      default = [ ];
      internal = true;
      description = "What was left out, said at each build and dry run.";
    };
    errors = mkOption {
      type = types.listOf types.str;
      default = [ ];
      internal = true;
      description = "What makes the plan impossible. All of them are shown at once.";
    };
  };
}
