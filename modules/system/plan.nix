{ config, lib, ... }:
let
  inherit (lib) mkOption types;

  users = config.home-manager.users;
  userNames = lib.attrNames users;

  placed =
    level: prefix:
    map (entry: entry // {
      inherit level;
      option = lib.showOption (prefix ++ entry.option);
    });

  plain = path: lib.toLower (lib.removeSuffix "/" (lib.replaceStrings [ "\\" ] [ "/" ] (toString path)));
  otherHomes = lib.concatLists (
    lib.mapAttrsToList (
      name: home:
      let
        profile = config.users.users.${name}.home;
        given = home.home.homeDirectory;
      in
      lib.optional (plain given != plain profile)
        "home-manager.users.${name}.home.homeDirectory is ${toString given}, but the profile is ${profile}; set users.users.${name}.home instead"
    ) users
  );

  failed = map (check: check.message) (lib.filter (check: !check.assertion) config.assertions);
in
{
  imports = [ ../plan-options.nix ];

  options = {
    assertions = mkOption {
      type = types.listOf types.unspecified;
      default = [ ];
      internal = true;
      description = "Conditions the config has to meet, each with a message.";
    };
    warnings = mkOption {
      type = types.listOf types.str;
      default = [ ];
      internal = true;
      description = "Warnings shown at each build and dry run.";
    };
    system.build = mkOption {
      type = types.lazyAttrsOf types.unspecified;
      default = { };
      internal = true;
      description = "What the config evaluates to. `plan` is read by win-rebuild.";
    };
    system.stateVersion = mkOption {
      type = types.ints.between 1 1;
      default = 1;
      description = "The nix-win version whose defaults this PC started with.";
    };
  };

  config = {
    assertions = [
      {
        assertion = lib.length userNames <= 1;
        message = "`home-manager.users` has ${lib.concatStringsSep ", " userNames}; nix-win sets up one user, the one who runs it.";
      }
    ];

    system.build.plan = {
      version = 1;
      user =
        if userNames == [ ] then
          null
        else
          let
            user = config.users.users.${lib.head userNames};
          in
          {
            inherit (user) name home;
          };
      entries =
        placed "system" [ ] config.nix-win.plan.entries
        ++ lib.concatLists (
          lib.mapAttrsToList (
            name: home: placed "home" [ "home-manager" "users" name ] home.nix-win.plan.entries
          ) users
        );
      notes =
        map (text: "warning: ${text}") config.warnings
        ++ config.nix-win.plan.notes
        ++ lib.concatMap (home: home.nix-win.plan.notes) (lib.attrValues users);
      errors =
        failed
        ++ otherHomes
        ++ config.nix-win.plan.errors
        ++ lib.concatMap (home: home.nix-win.plan.errors) (lib.attrValues users);
    };
  };
}
