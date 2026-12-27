{ config, lib, ... }:
let
  # By name, since comparing derivations computes their whole recipes.
  ownScript = lib.getName config.home.sessionVariablesPackage;
  names = lib.unique (map lib.getName config.home.packages);
in
{
  nix-win.plan.entries = map (
    name:
    lib.nixWin.entry {
      kind = "package";
      option = [ "home" "packages" ];
      value = { inherit name; };
    }
  ) (lib.remove ownScript names);
}
