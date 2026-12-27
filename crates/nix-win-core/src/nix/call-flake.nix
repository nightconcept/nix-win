# Calls the user's flake with the inputs flake.lock names. `args` is what flake.rs writes.
# An input that isn't on this PC yet stops the evaluation with a marker that names it: nix-win
# fetches it and starts again. `abort` and not `throw`, since `builtins.tryEval` catches a throw.
args:
let
  inherit (builtins) attrNames mapAttrs;

  flakes = mapAttrs (
    name: node:
    let
      path = if node.path != null then node.path else abort "nix-win:fetch:${node.fetch}:";
      sourceInfo = node.info // {
        outPath = path;
        # For `scoop.buckets`, which needs what is locked and not the files, so it never fetches them.
        nixWinBucket = node.bucket;
      };
      flake = import (path + "/flake.nix");
      inputs = mapAttrs (_: target: flakes.${target}) node.inputs;
      outputs = flake.outputs (inputs // { self = result; });
      result =
        outputs
        // sourceInfo
        // {
          _type = "flake";
          inherit inputs outputs sourceInfo;
        };
    in
    if node.flake then result else sourceInfo // { inherit sourceInfo; }
  ) args.nodes;

  root = flakes.${args.root}.outputs;
  hosts = root.windowsConfigurations or { };
  host = hosts.${args.host};
in
if !(hosts ? ${args.host}) then
  { hosts = attrNames hosts; }
else
  {
    plan =
      host.config.system.build.plan
        or (throw "windowsConfigurations.${args.host} isn't made with nix-win.lib.windowsSystem");
  }
