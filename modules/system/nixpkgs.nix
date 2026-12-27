{
  config,
  lib,
  nix-win,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.nixpkgs;

  dataFormats = {
    json = "json";
    toml = "toml";
    yaml = "yaml";
    yaml_1_1 = "yaml";
    yaml_1_2 = "yaml";
  };

  # A file that a build makes from data can't be read here. This keeps the data beside the
  # derivation, and win-rebuild writes the file.
  keepData = _final: prev: {
    # Some packages check their arguments with these types too.
    lib = prev.lib.extend (import ../../lib/overlay.nix);

    # The version a package has before the config's own overlays. See home.packages.
    nixWinVersionOf =
      name:
      let
        version = builtins.tryEval (prev.${name} or { }).version or null;
      in
      if version.success then version.value else null;

    formats = lib.mapAttrs (
      name: make:
      if dataFormats ? ${name} && lib.isFunction make then
        args:
        let
          format = make args;
        in
        # Tags turn some of the texts into other types.
        format
        // lib.optionalAttrs (!(args.tags or false)) {
          generate =
            fileName: value:
            format.generate fileName value
            // {
              nixWinData = {
                format = dataFormats.${name};
                json = builtins.toJSON value;
              };
            };
        }
      else
        make
    ) prev.formats;

    # An extension is only named here. For Windows, those with a program inside have no version.
    vscode-extensions =
      if prev.stdenv.hostPlatform.isWindows then
        prev.buildPackages.vscode-extensions
      else
        prev.vscode-extensions;
  };

  # The `pname` of `nodejs_22` is only `nodejs`, and by that it would get whatever version Scoop has now.
  # So such a package has its attribute's name here. Not an overlay, since `nodejs` is `nodejs_24` too and
  # asks for no version, and since nixpkgs applies overlays many times over.
  withVersionedNames =
    pkgs:
    let
      isDigit = lib.genAttrs (map toString (lib.range 0 9)) (_: true);
      endsInDigit = name: isDigit ? ${builtins.substring (builtins.stringLength name - 1) 1 name};
      # An override still has that version.
      noted =
        name: package:
        package
        // {
          nixWinName = name;
        }
        // lib.optionalAttrs (package ? override) {
          override = lib.mirrorFunctionArgs package.override (args: noted name (package.override args));
        }
        // lib.optionalAttrs (package ? overrideAttrs) {
          overrideAttrs = change: noted name (package.overrideAttrs change);
        };
      note = name: if lib.isDerivation pkgs.${name} then noted name pkgs.${name} else pkgs.${name};
    in
    pkgs // lib.genAttrs (lib.filter endsInDigit (lib.attrNames pkgs)) note;
in
{
  options.nixpkgs = {
    config = mkOption {
      type = types.attrsOf types.raw;
      default = { };
      description = "The configuration of nixpkgs, such as `allowUnfree`.";
    };
    overlays = mkOption {
      type = types.listOf types.raw;
      default = [ ];
      description = "Overlays for nixpkgs.";
    };
    hostPlatform = mkOption {
      type = types.raw;
      default =
        lib.systems.examples.mingw-msvcrt-x86_64 or lib.systems.examples.mingwW64;
      defaultText = lib.literalExpression "lib.systems.examples.mingw-msvcrt-x86_64";
      description = "The platform packages are for.";
    };
  };

  # Nothing is ever built from this: it gives names, versions and `isWindows`.
  config._module.args.pkgs = withVersionedNames (
    import nix-win.nixpkgs {
      localSystem = "x86_64-linux";
      crossSystem = cfg.hostPlatform;
      config = {
        allowUnsupportedSystem = true;
        allowBroken = true;
      }
      // cfg.config;
      overlays = [ keepData ] ++ cfg.overlays;
    }
  );
}
