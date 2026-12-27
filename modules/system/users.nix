{
  config,
  lib,
  ...
}:
let
  inherit (lib) mkOption types;
  # `home-manager.useUserPackages` puts one package here, which holds `home.packages`.
  expected = if config.home-manager.useUserPackages then 1 else 0;
in
{
  options.users.users = mkOption {
    default = { };
    description = "The users of this PC. nix-win doesn't create them.";
    type = types.attrsOf (
      types.submodule (
        { name, ... }:
        {
          options = {
            name = mkOption {
              type = types.str;
              default = name;
              description = "The name of the user.";
            };
            home = mkOption {
              type = types.path;
              default = "C:/Users/${name}";
              apply = home: lib.replaceStrings [ "\\" ] [ "/" ] (toString home);
              description = "The user's profile folder.";
            };
            uid = mkOption {
              type = types.nullOr types.int;
              default = null;
              internal = true;
              description = "Read by Home Manager; Windows has no such number.";
            };
            packages = mkOption {
              type = types.listOf types.raw;
              default = [ ];
              internal = true;
              description = "Set by Home Manager with `useUserPackages`.";
            };
          };
        }
      )
    );
  };

  config.nix-win.plan.errors = lib.concatLists (
    lib.mapAttrsToList (
      name: user:
      lib.optional (lib.length user.packages > expected)
        "users.users.${name}.packages isn't supported; use home-manager.users.${name}.home.packages"
    ) config.users.users
  );
}
