{
  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    nix-win = {
      url = "path:..";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.home-manager.follows = "home-manager";
    };
  };

  outputs =
    { nix-win, ... }@inputs:
    {
      windowsConfigurations.example = nix-win.lib.windowsSystem {
        modules = [
          {
            system.stateVersion = 1;
            home-manager.extraSpecialArgs = { inherit inputs; };
            home-manager.users.example = import ./home.nix;
          }
        ];
      };
    };
}
