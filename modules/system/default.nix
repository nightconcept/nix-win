# One file per kind of setting, so that each can grow by itself.
{
  imports = [
    ./plan.nix
    ./nixpkgs.nix
    ./users.nix
    ./home-manager.nix

    ./activation-scripts.nix
    ./defaults.nix
    ./environment.nix
    ./hibernate.nix
    ./npm.nix
    ./optional-features.nix
    ./remove-apps.nix
    ./scheduled-tasks.nix
    ./scoop.nix
    ./services.nix
    ./versions.nix
    ./winget.nix
  ];
}
