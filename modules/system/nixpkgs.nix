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
  config._module.args.pkgs = import nix-win.nixpkgs {
    localSystem = "x86_64-linux";
    crossSystem = cfg.hostPlatform;
    config = {
      allowUnsupportedSystem = true;
      allowBroken = true;
    }
    // cfg.config;
    overlays = [ keepData ] ++ cfg.overlays;
  };
}
