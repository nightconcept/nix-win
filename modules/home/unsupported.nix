# Results of Home Manager that Windows can't have. What Home Manager's own modules set is left
# out and listed; what the user's modules set stops the build.
{
  config,
  lib,
  options,
  nix-win,
  ...
}:
let
  own = lib.nixWin.definitionsOutside [ nix-win.home-manager ];

  activeNames =
    isActive: names: definitions:
    lib.unique (
      lib.concatMap (
        def: lib.filter (name: names ? ${name} && isActive def.value.${name}) (lib.attrNames def.value)
      ) definitions
    );
  ownActivation = activeNames (script: lib.nixWin.activeParts script != [ ]) config.home.activation (
    own options.home.activation
  );
  skippedActivation = lib.subtractLists ownActivation (lib.attrNames config.home.activation);

  leaves = path: tree: if lib.isOption tree then [ { inherit path; option = tree; } ] else
    lib.concatLists (lib.mapAttrsToList (name: leaves (path ++ [ name ])) tree);
  ownLeaves =
    path: tree:
    lib.concatMap (
      leaf:
      let
        definitions = own leaf.option;
      in
      if definitions == [ ] then
        [ ]
      else if lib.all (def: lib.isAttrs def.value) definitions then
        map (name: leaf.path ++ [ name ]) (
          lib.filter (name: leaf.option.value.${name}.enable or true) (
            activeNames lib.nixWin.setsSomething leaf.option.value definitions
          )
        )
      else
        [ leaf.path ]
    ) (leaves path tree);

  ownBash = lib.filter (name: lib.any (def: def.value != "") (own options.home.${name})) [
    "sessionVariablesExtra"
    "extraBuilderCommands"
    "extraProfileCommands"
  ];

  # Evaluating the default of `systemctlPath` takes seconds, and it configures nothing by itself.
  userUnits = lib.removeAttrs options.systemd.user [ "systemctlPath" ];

  managedUnits = lib.concatMap (
    kind: map (name: "systemd.user.${kind}.${name}") (lib.attrNames config.systemd.user.${kind})
  ) [ "services" "timers" "sockets" "paths" ];
in
{
  nix-win.plan = {
    errors =
      map (
        name: "home.activation.${name} is Bash, which nix-win never runs; use windows.activation.${name} (PowerShell)"
      ) ownActivation
      ++ map (name: "home.${name} is Bash, which nix-win never runs") ownBash
      ++ map (path: "${lib.showOption path} has no counterpart on Windows; set it only on other systems") (
        ownLeaves [ "systemd" "user" ] userUnits ++ ownLeaves [ "launchd" ] options.launchd
      );

    notes =
      lib.optional (skippedActivation != [ ])
        "skipped, since they are Home Manager's own and Bash: home.activation.{${lib.concatStringsSep ", " skippedActivation}}"
      ++ map (name: "${name}, from Home Manager, is skipped") managedUnits;
  };
}
