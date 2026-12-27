{ config, lib, ... }:
{
  nix-win.plan.entries = lib.mapAttrsToList (
    name: command:
    lib.nixWin.entry {
      kind = "powershell";
      option = [ "home" "shellAliases" name ];
      value.alias = { inherit name command; };
    }
  ) config.home.shellAliases;
}
