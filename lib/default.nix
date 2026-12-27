{ nixpkgs, home-manager }:
let
  lib = (import "${nixpkgs}/lib").extend (import ./overlay.nix);
in
{
  windowsSystem =
    {
      modules ? [ ],
      specialArgs ? { },
    }:
    lib.evalModules {
      class = "windows";
      specialArgs = {
        inherit lib;
        modulesPath = toString ../modules/system;
        # As strings: nova-nix refuses a Nix path value that Home Manager then puts in a store path.
        nix-win = {
          nixpkgs = toString nixpkgs;
          home-manager = toString home-manager;
        };
      }
      // specialArgs;
      modules = [ ../modules/system ] ++ modules;
    };
}
