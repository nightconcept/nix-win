{
  config,
  lib,
  options,
  nix-win,
  ...
}:
let
  isSet = name: value: lib.nixWin.inOption [ "home" "sessionVariables" name ] (value != null);
  # Home Manager fills PATH from `home.sessionPath`.
  searchVariables = lib.filterAttrs (
    name: folders: name != "PATH" && folders != [ ]
  ) config.home.sessionSearchVariables;
  ownSearchVariables = lib.concatMap (def: lib.attrNames def.value) (
    lib.nixWin.definitionsOutside [ nix-win.home-manager ] options.home.sessionSearchVariables
  );
in
{
  nix-win.plan = {
    entries =
      lib.mapAttrsToList (
        name: value:
        lib.nixWin.entry {
          kind = "variable";
          option = [ "home" "sessionVariables" name ];
          value = {
            inherit name;
            value = toString value;
          };
        }
      ) (lib.filterAttrs isSet config.home.sessionVariables)
      ++ map (
        entry:
        lib.nixWin.entry {
          kind = "pathEntry";
          option = [ "home" "sessionPath" ];
          value = { inherit entry; };
        }
      ) (config.home.sessionSearchVariables.PATH or [ ]);

    errors = map (
      name: "home.sessionSearchVariables.${name} isn't supported on Windows; use home.sessionVariables"
    ) (lib.filter (name: lib.elem name ownSearchVariables) (lib.attrNames searchVariables));

    notes =
      map (name: "home.sessionSearchVariables.${name}, set by Home Manager, is skipped") (
        lib.filter (name: !(lib.elem name ownSearchVariables)) (lib.attrNames searchVariables)
      )
      ++ lib.optional (
        config.home.sessionVariablesExtra != ""
      ) "home.sessionVariablesExtra is Bash, so it is skipped";
  };
}
