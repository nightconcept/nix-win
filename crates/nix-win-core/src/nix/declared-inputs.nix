# What flake.nix declares, in the form flake.lock keeps it, so that a stale lock is found.
flakeFile:
let
  flake = import flakeFile;
  split = text: builtins.filter (part: part != "" && builtins.isString part) (builtins.split "/" text);
  # nova-nix's `parseFlakeRef` refuses `./x`, which Nix reads as `path:./x`.
  withScheme = url: if builtins.match "[.][.]?([/?].*)?" url == null then url else "path:${url}";
  describe = input: {
    follows = if input ? follows then split input.follows else null;
    original =
      if input ? follows then
        null
      else if input ? type then
        removeAttrs input [
          "flake"
          "inputs"
        ]
      else if input ? url then
        builtins.parseFlakeRef (withScheme input.url)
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
