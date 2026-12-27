_final: prev:
let
  isWindowsPath =
    x: prev.isStringLike x && builtins.match "[A-Za-z]:[/\\\\].*" (toString x) != null;

  isActive =
    value:
    if !(prev.isAttrs value) then
      true
    else
      {
        "if" = value.condition && isActive value.content;
        merge = prev.any isActive value.contents;
        override = isActive value.content;
        order = isActive value.content;
      }
      .${value._type or ""} or true;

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
    # One entry of the plan. `option` is the path of the option that set it. The plan format is in
    # docs/architecture.md, and each kind has its applier in crates/nix-win-core/src/kinds.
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
          value
          needsAdmin
          ;
      };

    # The definitions of an option made by files below none of the given folders.
    definitionsOutside =
      folders: option:
      prev.filter (
        def: !(prev.any (folder: prev.hasPrefix "${folder}/" (toString def.file)) folders)
      ) option.definitionsWithLocations;

    inherit isActive;
  };
}
