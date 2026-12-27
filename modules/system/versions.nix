{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  file = config.nix-win.versionsFile;
in
{
  options.nix-win = {
    versionsFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      # The plan has the path as text; a Nix path in it would be copied to the store.
      apply = file: if file == null then null else toString file;
      example = lib.literalExpression "./versions.json";
      description = ''
        The file with the versions of winget and npm packages, inside your flake. `win-rebuild
        update-versions` writes it.
      '';
    };
    versions = mkOption {
      type = types.attrsOf (types.attrsOf types.str);
      internal = true;
      readOnly = true;
      description = "What `versionsFile` holds: versions by package, for each manager.";
    };
  };

  config.nix-win.versions =
    if file == null || !builtins.pathExists file then
      { }
    else
      lib.nixWin.inOption [ "nix-win" "versionsFile" ] (builtins.fromJSON (builtins.readFile file));
}
