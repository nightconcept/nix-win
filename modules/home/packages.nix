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
  # A package without a `pname` has the platform in its name.
  nameOf = package: lib.removeSuffix "-${pkgs.stdenv.hostPlatform.config}" (lib.getName package);
  names = lib.remove ownScript (lib.unique (map nameOf config.home.packages));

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
    in
    "home.packages has ${name}, and nix-win knows no Scoop app for it; set ${option} to one, such as \"main/${name}\", or to null to install nothing";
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
