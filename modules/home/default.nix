# One file per kind of setting, so that each can grow by itself.
{ lib, ... }:
{
  imports = [
    ../plan-options.nix

    ./files.nix
    ./file-locations.nix
    ./session.nix
    ./packages.nix
    ./unsupported.nix

    ./activation.nix
    ./file-manager.nix
    ./editor-extensions.nix
    ./powershell.nix
    ./powershell-hooks.nix
    ./start-menu.nix
    ./startup.nix
    ./taskbar.nix
  ];

  # Man pages are for a `man` that Windows doesn't have.
  manual.manpages.enable = lib.mkDefault false;
  programs.man.enable = lib.mkDefault false;
}
