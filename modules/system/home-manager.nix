{
  config,
  lib,
  nix-win,
  ...
}:
let
  inherit (lib) mkOption types;
in
{
  # The part Home Manager's NixOS and nix-darwin modules share.
  imports = [ "${nix-win.home-manager}/nixos/common.nix" ];

  options = {
    # Home Manager's shared part reads and sets these.
    nix.enable = mkOption {
      type = types.bool;
      default = false;
      internal = true;
      readOnly = true;
      description = "Always false: there is no Nix on Windows for Home Manager to configure.";
    };
    environment.pathsToLink = mkOption {
      type = types.listOf types.str;
      default = [ ];
      internal = true;
      description = "Set by Home Manager with `useUserPackages`; Windows has no such links.";
    };
  };

  config = {
    users.users = lib.mapAttrs (_: _: { }) config.home-manager.users;

    home-manager = {
      useGlobalPkgs = lib.mkDefault true;
      extraSpecialArgs = {
        inherit nix-win;
      };
      sharedModules = [ ../home ];
    };

    assertions = [
      {
        assertion = config.home-manager.useGlobalPkgs;
        message = "`home-manager.useGlobalPkgs` has to stay true: packages for Windows come from the system's nixpkgs.";
      }
    ];
  };
}
