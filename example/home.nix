{ config, pkgs, ... }:
{
  home.stateVersion = "26.11";

  programs.git = {
    enable = true;
    settings = {
      user.name = "Example";
      user.email = "example@example.com";
      init.defaultBranch = "main";
    };
  };

  programs.starship = {
    enable = true;
    settings = {
      add_newline = false;
      character.success_symbol = "[❯](green)";
    };
  };

  home.file.".hello".text = ''
    Hello from ${if pkgs.stdenv.hostPlatform.isWindows then "Windows" else "elsewhere"}, ${config.home.username}.
  '';

  home.sessionVariables.EDITOR = "code --wait";
}
