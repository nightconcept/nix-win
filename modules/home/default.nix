# One file per kind of setting, so that each can grow by itself.
{ lib, ... }:
{
  imports = [
    ../plan-options.nix

    ./files.nix
    ./session.nix
    ./packages.nix
    ./shell-aliases.nix
    ./unsupported.nix

    ./activation.nix
    ./file-manager.nix
    ./powershell.nix
    ./startup.nix
    ./taskbar.nix
  ];

  # Man pages are for a `man` that Windows doesn't have.
  manual.manpages.enable = lib.mkDefault false;
  programs.man.enable = lib.mkDefault false;
}
