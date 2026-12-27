# What flake.nix declares, in the form flake.lock keeps it, so that a stale lock is found.
flakeFile:
let
  flake = import flakeFile;
  split = text: builtins.filter (part: part != "" && builtins.isString part) (builtins.split "/" text);
  describe = input: {
    follows = if input ? follows then split input.follows else null;
    original =
      if input ? follows then
        null
      else if input ? url then
        builtins.parseFlakeRef input.url
      else if input ? type then
        removeAttrs input [
          "flake"
          "inputs"
        ]
      else
        null;
    flake = input.flake or true;
    inputs = builtins.mapAttrs (_: describe) (input.inputs or { });
  };
in
{
  inputs = builtins.mapAttrs (_: describe) (flake.inputs or { });
  arguments = builtins.attrNames (builtins.functionArgs flake.outputs);
}
