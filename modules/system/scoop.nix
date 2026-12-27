{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  manager = import ../package-manager.nix {
    inherit lib;
    manager = "scoop";
    cleanups = [
      "none"
      "uninstall"
      "zap"
    ];
  };
  cfg = config.scoop;

  app = types.submodule {
    options = {
      name = mkOption {
        type = types.str;
        description = "The bucket and the app, such as `main/ripgrep`.";
      };
      hold = mkOption {
        type = types.nullOr types.bool;
        default = null;
        description = ''
          `true` keeps the installed version, and `false` releases a hold. With `null`, an app held by
          hand in Scoop is left alone.
        '';
      };
    };
  };

  # win-rebuild adds `nixWinBucket` to each input. Reading anything else of a bucket would fetch it whole.
  buckets = lib.mapAttrsToList (
    name: input:
    let
      ofInput = if lib.isAttrs input then input.nixWinBucket or { } else { };
    in
    {
      inherit name;
      option = lib.showOption [
        "scoop"
        "buckets"
        name
      ];
      url = ofInput.url or null;
      rev = ofInput.rev or null;
      hasLogin = ofInput.hasLogin or false;
      error =
        ofInput.error
          or "it isn't an input of your flake; add the bucket to `inputs` with `flake = false`, and set this to `inputs.<name>`";
    }
  ) cfg.buckets;

  plan = manager.plan {
    inherit cfg;
    list = "apps";
    settings = {
      inherit (cfg) keepData tokenFiles;
      buckets = map (bucket: { inherit (bucket) name url rev; }) buckets;
    };
  };
in
{
  options.scoop = manager.options // {
    buckets = mkOption {
      type = types.attrsOf types.raw;
      default = { };
      example = lib.literalExpression "{ main = inputs.scoop-main; }";
      description = ''
        Buckets by name. Each is an input of your flake with `flake = false`, and flake.lock has its
        commit.
      '';
    };
    apps = mkOption {
      type = types.listOf (types.coercedTo types.str (name: { inherit name; }) app);
      default = [ ];
      description = "Apps to install, such as `main/ripgrep`.";
    };
    names = mkOption {
      type = types.attrsOf (types.nullOr types.str);
      default = { };
      example = {
        wezterm = "versions/wezterm-nightly";
        less = null;
      };
      description = ''
        Scoop apps for the packages in `home.packages`, by the package's name; added to nix-win's own
        map. A package such as `nodejs_22` goes by that name, since `nodejs` stands for any version.
        Nothing is installed for a package with `null`.
      '';
    };
    keepData = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Apps whose data `zap` leaves alone.";
    };
    tokenFiles = mkOption {
      type = types.attrsOf types.str;
      default = { };
      example."forge.example.org" = "C:/Users/me/.config/forge/token";
      description = ''
        For each host whose downloads need a token, the file with the token. The file is read only when
        such a download starts. Write its path as a string, since a Nix path can end up in the store.
      '';
    };
  };

  config.nix-win.plan = {
    inherit (plan) entries;
    notes =
      plan.notes
      ++ map (
        bucket: "${bucket.option}: the login in its URL isn't used, so git needs credentials of its own"
      ) (lib.filter (bucket: bucket.hasLogin) buckets);
    errors = map (bucket: "${bucket.option}: ${bucket.error}") (
      lib.filter (bucket: bucket.url == null) buckets
    );
  };
}
