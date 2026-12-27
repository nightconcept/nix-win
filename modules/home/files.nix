{
  config,
  lib,
  options,
  pkgs,
  nix-win,
  ...
}:
let
  files = lib.filterAttrs (
    name: file: file.enable && !(lib.elem name config.nix-win.files.handled)
  ) config.home.file;

  textFile = pkgs.writeText "text" "";
  # Its check reads the file and doesn't change it.
  scriptCheck = (pkgs.writeShellScript "script" "").checkPhase;
  builderOf = source: map baseNameOf source.args;

  # The text of a derivation is its contents only when nothing but nixpkgs' `writeTextFile` made it.
  isTextFile =
    source:
    lib.isString (source.text or null)
    && (source.destination or null) == ""
    && (source.buildCommand or null) == textFile.buildCommand
    && lib.elem (source.checkPhase or null) [
      ""
      scriptCheck
    ]
    && lib.length source.nativeBuildInputs == lib.length textFile.nativeBuildInputs
    && source.buildInputs == [ ]
    && builderOf source == builderOf textFile
    && lib.subtractLists (
      lib.attrNames textFile.drvAttrs
      ++ [
        "pname"
        "version"
      ]
    ) (lib.attrNames source.drvAttrs) == [ ];

  # Home Manager writes ordered TOML and JSON with a build of its own.
  orderedData =
    source:
    let
      command = lib.trim (source.buildCommand or "");
      # Checking the result against a schema doesn't change it.
      check = ''check-jsonschema( [\]?[[:space:]]*(--[a-z-]+=[^[:space:];&|<>`$()]+|"[$]out"))+'';
      isCommand =
        start:
        let
          rest = lib.trim (lib.removePrefix start command);
        in
        lib.hasPrefix start command && (rest == "" || builtins.match check rest != null);
    in
    if
      !(lib.elem "value" (source.passAsFile or [ ]))
      || !lib.isString (source.value or null)
      || builderOf source != builderOf textFile
    then
      null
    else if isCommand ''json2toml "$valuePath" "$out"'' then
      "toml"
    else if isCommand ''jq . "$valuePath" > "$out"'' then
      "json"
    else
      null;

  # Nothing is built, so the contents have to be known from the evaluation alone.
  contentsOf =
    file:
    let
      inherit (file) source;
      path = toString source;
    in
    if lib.isDerivation source then
      if source ? nixWinData then
        source.nixWinData
      else if orderedData source != null then
        {
          format = orderedData source;
          json = source.value;
        }
      else if isTextFile source then
        { inherit (source) text; }
      else
        null
    else if lib.hasPrefix "/nix/store/" path then
      null
    else
      { source = path; };

  isKnown = file: contentsOf file != null;

  # `xdg` passes its files on to `home.file`, which then don't show who made them.
  fileOptions = lib.filter (path: lib.hasAttrByPath path options) (
    [
      [
        "home"
        "file"
      ]
    ]
    ++ map (kind: [ "xdg" "${kind}File" ]) [
      "cache"
      "config"
      "data"
      "state"
    ]
  );

  # A function or a file can't be looked into, and only its author can say what it sets.
  mayHaveHook = part: !(lib.isAttrs part) || part ? onChange;
  setsHook = part: !(lib.isAttrs part) || lib.nixWin.setsSomething part.onChange;

  hooks =
    path: definitions: isHook:
    let
      result = lib.getAttrFromPath path config;
      isSetBy =
        name: def: def.value ? ${name} && lib.any isHook (lib.nixWin.activeParts def.value.${name});
    in
    lib.filter (name: lib.any (isSetBy name) definitions) (
      lib.attrNames (lib.filterAttrs (_: file: file.enable) result)
    );
  hookName = path: name: lib.showOption (path ++ [ name "onChange" ]);

  ownHooks = lib.concatMap (
    path:
    let
      definitions = lib.nixWin.definitionsOutside [ nix-win.home-manager ] (
        lib.getAttrFromPath path options
      );
      isSet = name: (lib.getAttrFromPath path config).${name}.onChange != "";
    in
    map (hookName path) (
      lib.filter isSet (hooks path definitions (part: mayHaveHook part && setsHook part))
    )
  ) fileOptions;

  # By their definitions, since the text of a hook often names a program, and nova-nix takes
  # seconds for that or fails.
  skippedHooks = lib.concatMap (
    path:
    let
      definitions = lib.filter (
        def:
        lib.hasPrefix "${nix-win.home-manager}/" (toString def.file)
        && !(lib.hasPrefix "${nix-win.home-manager}/modules/misc/xdg" (toString def.file))
      ) (lib.getAttrFromPath path options).definitionsWithLocations;
    in
    map (hookName path) (
      lib.subtractLists config.nix-win.files.handled (hooks path definitions mayHaveHook)
    )
  ) fileOptions;

  unknownFolders = lib.unique (
    lib.filter (folder: folder != null) (
      lib.mapAttrsToList (_: file: config.nix-win.files.unknownFolder file.target) files
    )
  );
in
{
  options.nix-win.files.handled = lib.mkOption {
    type = lib.types.listOf lib.types.str;
    default = [ ];
    internal = true;
    description = "Names in `home.file` that another module puts in the plan in its own way.";
  };

  config.nix-win.plan = {
    entries = lib.mapAttrsToList (
      name: file:
      lib.nixWin.entry {
        kind = "file";
        option = [ "home" "file" name ];
        value = {
          path = config.nix-win.files.locate file.target;
          contents = contentsOf file;
        };
      }
    ) (lib.filterAttrs (_: isKnown) files);

    errors = lib.mapAttrsToList (
      name: file:
      "home.file.\"${name}\" is made by a build (${file.source.name or (toString file.source)}), and nix-win builds nothing; give it a text or a source of your own, or turn off what sets it"
    ) (lib.filterAttrs (_: file: !isKnown file) files)
    ++ map (
      option: "${option} is Bash, which nix-win never runs; use windows.activation (PowerShell)"
    ) ownHooks;

    notes =
      map (option: "${option} is Bash, so it doesn't run on Windows") skippedHooks
      ++ map (
        folder:
        "nix-win doesn't know where the program of ${folder} reads it on Windows; if that is another place, set windows.fileLocations.\"${folder}\""
      ) unknownFolders
      ++ lib.mapAttrsToList (
        name: _: "home.file.\"${name}\".executable does nothing: a file on Windows runs by its extension"
      ) (lib.filterAttrs (_: file: file.executable == true) files);
  };
}
