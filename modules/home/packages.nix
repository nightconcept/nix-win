{
  config,
  lib,
  osConfig,
  pkgs,
  ...
}:
let
  inherit (osConfig) scoop;

  # By name, since comparing derivations computes their whole recipes.
  ownScript = lib.getName config.home.sessionVariablesPackage;
  family =
    name:
    let
      base = builtins.match "(.*[^0-9_])[0-9_]*" name;
    in
    if base == null then name else lib.head base;
  # The attribute that nixpkgs has for this version, such as `nodejs_22` for `nodejs` 22.23.1.
  versionedName =
    name: version:
    let
      parts = lib.splitVersion version;
      starts = lib.genList (n: lib.concatStrings (lib.take (n + 1) parts)) (lib.length parts);
      digits = lib.replaceStrings [ "_" ] [ "" ];
      matches =
        attr:
        attr != name && family attr == name && lib.elem (digits (lib.removePrefix name attr)) starts;
      found = lib.filter matches (lib.attrNames pkgs);
    in
    lib.foldl' (
      best: attr: if lib.stringLength attr > lib.stringLength best then attr else best
    ) name found;

  # A package without a `pname` has the platform in its name.
  plainName =
    package: lib.removeSuffix "-${pkgs.stdenv.hostPlatform.config}" (lib.getName package);
  nameOf =
    package:
    let
      name = plainName package;
      versioned = package.nixWinName or null;
      version = package.version or null;
      usual = pkgs.nixWinVersionOf name;
      # An overlay such as `nodejs = prev.nodejs_22` asks for a version by the plain name.
      chosen = versionedName name version;
    in
    if versioned != null && family versioned == family name then
      versioned
    else if version == null || usual == null || version == usual then
      name
    else if chosen == versionedName name usual then
      name
    else
      chosen;
  names = lib.remove ownScript (lib.unique (map nameOf config.home.packages));
  # Not by its last digit, since `lz4` is no version of `lz`.
  versionedNames = map nameOf (
    lib.filter (package: nameOf package != plainName package) config.home.packages
  );

  known = import ../../data/scoop-names.nix // scoop.names;
  unmapped = lib.filter (name: !(known ? ${name})) names;
  mapped = lib.filter (name: known.${name} or null != null) names;

  errorFor =
    name:
    let
      option = lib.showOption [
        "scoop"
        "names"
        name
      ];
      isVersioned = lib.elem name versionedNames;
      what = if isVersioned then "Scoop app of that version" else "Scoop app for it";
      example = if isVersioned then family name else name;
    in
    "home.packages has ${name}, and nix-win knows no ${what}; set ${option} to one, such as \"main/${example}\", or to null to install nothing";
in
{
  nix-win.plan = {
    entries = lib.optionals scoop.enable (
      map (
        name:
        lib.nixWin.entry {
          kind = "package";
          option = [
            "home"
            "packages"
          ];
          value = {
            inherit name;
            app = known.${name};
          };
        }
      ) mapped
    );
    errors = lib.optionals scoop.enable (map errorFor unmapped);
    notes = lib.optional (
      !scoop.enable && names != [ ]
    ) "home.packages has ${lib.concatStringsSep ", " names}, which nothing installs, since scoop.enable is false";
  };
}
