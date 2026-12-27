# Where Windows programs read the files that Home Manager puts in the folders of other systems.
{
  config,
  lib,
  osConfig,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.windows.fileLocations;

  home = "${toString config.home.homeDirectory}/";
  inProfile = path: lib.removePrefix home (lib.replaceStrings [ "\\" ] [ "/" ] (toString path));
  configHome = inProfile config.xdg.configHome;
  baseFolders = [ configHome ] ++ map inProfile [
    config.xdg.dataHome
    config.xdg.stateHome
    config.xdg.cacheHome
  ];

  roaming = name: "AppData/Roaming/${name}";
  local = name: "AppData/Local/${name}";

  # These read the same folder as elsewhere.
  unmoved = [
    "git"
    "mise"
    "starship.toml"
    "wezterm"
  ];

  # These don't look at XDG_CONFIG_HOME on Windows.
  moved = {
    alacritty = roaming "alacritty";
    bat = roaming "bat";
    helix = roaming "helix";
    jj = roaming "jj";
    yazi = roaming "yazi/config";
    zed = roaming "Zed";
  };

  # These read the same folder as elsewhere once XDG_CONFIG_HOME is set.
  movedWithoutXdg = {
    gh = roaming "GitHub CLI";
    ghostty = local "ghostty";
    "ghostty/config" = local "ghostty/config.ghostty";
    k9s = local "k9s";
    lazygit = local "lazygit";
    nushell = roaming "nushell";
    nvim = local "nvim";
  };
  xdgVariable = config.home.sessionVariables.XDG_CONFIG_HOME or null;
  hasXdg = xdgVariable != null;

  profile = lib.toLower (lib.removeSuffix "/" home);
  # The value of a variable may name the profile.
  comparable =
    path:
    lib.removeSuffix "/" (
      lib.replaceStrings
        [ "\\" "\${home}" "$home" "%userprofile%" ]
        [ "/" profile profile profile ]
        (lib.toLower (toString path))
    );

  # Scoop turns on the portable mode of these, which keeps everything in one folder.
  scoopApps = lib.optionals osConfig.scoop.enable (
    map (app: baseNameOf app.name) osConfig.scoop.apps
  );
  editorLocations =
    name: editor:
    let
      program = config.programs.${name};
      data = "scoop/persist/${name}/data";
      isPortable = editor.scoopIsPortable && (program.package != null || lib.elem name scoopApps);
    in
    lib.optionalAttrs program.enable (
      if isPortable then
        {
          "${configHome}/${editor.name}" = "${data}/user-data";
          "${editor.folder}/argv.json" = "${data}/argv.json";
        }
      else
        { "${configHome}/${editor.name}" = roaming editor.name; }
    );

  known =
    lib.mapAttrs' (name: lib.nameValuePair "${configHome}/${name}") (
      lib.genAttrs unmoved (_: null)
      // moved
      // lib.mapAttrs (_: location: if hasXdg then null else location) movedWithoutXdg
    )
    // lib.concatMapAttrs editorLocations (import ./editors.nix);

  isAt = path: folder: path == folder || lib.hasPrefix "${folder}/" path;
  # The longest one, so that a file can go elsewhere than its folder.
  ruleFor =
    path:
    lib.foldl' (
      best: folder:
      if isAt path folder && (best == null || lib.stringLength folder > lib.stringLength best) then
        folder
      else
        best
    ) null (lib.attrNames cfg);

  locate =
    target:
    let
      path = inProfile target;
      rule = ruleFor path;
    in
    if rule == null || cfg.${rule} == null then target else cfg.${rule} + lib.removePrefix rule path;

  unknownFolder =
    target:
    let
      path = inProfile target;
      base = lib.findFirst (folder: lib.hasPrefix "${folder}/" path) null baseFolders;
      first = lib.head (lib.splitString "/" (lib.removePrefix "${base}/" path));
    in
    # Home Manager makes a `.keep` to have the folder.
    if base == null || first == ".keep" || ruleFor path != null then null else "${base}/${first}";
in
{
  options = {
    windows.fileLocations = mkOption {
      type = types.attrsOf (types.nullOr types.str);
      example = {
        ".config/btop" = "scoop/persist/btop";
        ".config/fastfetch" = null;
      };
      description = ''
        Where a file or folder goes instead, for programs that read another place on Windows. Both
        paths are below the profile; the second can also be a full path. Null leaves it where it is.
        The programs nix-win knows are in here already, and a value of your own replaces the known one.
      '';
    };

    nix-win.files = {
      locate = mkOption {
        type = types.raw;
        internal = true;
        readOnly = true;
        description = "Gives the place on Windows for the target of a file.";
      };
      unknownFolder = mkOption {
        type = types.raw;
        internal = true;
        readOnly = true;
        description = "Gives the folder of a target if nobody said where Windows has it, or null.";
      };
    };
  };

  config = {
    windows.fileLocations = lib.mapAttrs (_: lib.mkDefault) known;
    nix-win.files = { inherit locate unknownFolder; };

    nix-win.plan.errors =
      lib.optional (hasXdg && comparable xdgVariable != comparable config.xdg.configHome)
        "home.sessionVariables.XDG_CONFIG_HOME is ${toString xdgVariable}, where programs would look, but the files go to xdg.configHome, ${config.xdg.configHome}; set xdg.enable and xdg.configHome, and leave the variable to them";
  };
}
