_final: prev:
let
  isWindowsPath =
    x: prev.isStringLike x && builtins.match "[A-Za-z]:[/\\\\].*" (toString x) != null;

  # What is left of a definition without `mkIf`, `mkMerge`, `mkForce` and `mkOrder`.
  activeParts =
    value:
    if !(prev.isAttrs value) then
      [ value ]
    else
      {
        "if" = prev.optionals value.condition (activeParts value.content);
        merge = prev.concatMap activeParts value.contents;
        override = activeParts value.content;
        order = activeParts value.content;
      }
      .${value._type or ""} or [ value ];

  setsSomething =
    value:
    prev.any (
      part:
      !(prev.isAttrs part)
      || part == { }
      || prev.isDerivation part
      || prev.any setsSomething (prev.attrValues part)
    ) (activeParts value);

  # win-rebuild shows the last option an error was found under, and the module system names the
  # option that holds the plan.
  inOption =
    path: builtins.addErrorContext "while evaluating the option `${prev.showOption path}':";

  # `home-manager.users.me = ./home.nix` gives a submodule a path.
  takesPaths =
    type:
    type
    // {
      check = x: isWindowsPath x || type.check x;
      # A plain function: with `merge.v2` the module system would use the check inside it.
      merge = loc: defs: type.merge loc defs;
      substSubModules = modules: takesPaths (type.substSubModules modules);
    };
in
{
  types = prev.types // {
    submodule = modules: takesPaths (prev.types.submodule modules);
    submoduleWith = args: takesPaths (prev.types.submoduleWith args);

    # Upstream takes only paths that start with a slash, which no path on Windows does.
    path = prev.types.path // {
      # The path of a derivation takes seconds to compute, and nothing here needs it.
      check = x: prev.isDerivation x || isWindowsPath x || prev.types.path.check x;
    };
  };

  nixWin = {
    entry =
      {
        kind,
        option,
        value,
        needsAdmin ? false,
      }:
      {
        inherit
          kind
          option
          needsAdmin
          ;
        value = inOption option (builtins.deepSeq value value);
      };

    definitionsOutside =
      folders: option:
      prev.filter (
        def: !(prev.any (folder: prev.hasPrefix "${folder}/" (toString def.file)) folders)
      ) option.definitionsWithLocations;

    inherit activeParts inOption setsSomething;
  };
}
