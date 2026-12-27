{ config, lib, ... }:
let
  files = lib.filterAttrs (_: file: file.enable) config.home.file;

  # Home Manager writes ordered TOML and JSON with a build of its own.
  orderedData =
    source:
    let
      command = lib.trim (source.buildCommand or "");
      after = start: lib.removePrefix start command;
      isCommand =
        start:
        lib.hasPrefix start command
        # Checking the result against a schema doesn't change it.
        && (after start == "" || lib.hasPrefix "check-jsonschema " (lib.trim (after start)));
    in
    if !(lib.elem "value" (source.passAsFile or [ ])) || !lib.isString (source.value or null) then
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
    if file.text != null then
      { inherit (file) text; }
    else if lib.isDerivation source then
      if source ? nixWinData then
        source.nixWinData
      else if orderedData source != null then
        {
          format = orderedData source;
          json = source.value;
        }
      else if lib.isString (source.text or null) && (source.destination or "") == "" then
        { inherit (source) text; }
      else
        null
    else if lib.hasPrefix "/nix/store/" path then
      null
    else
      { source = path; };

  isKnown = file: contentsOf file != null;
in
{
  nix-win.plan = {
    entries = lib.mapAttrsToList (
      name: file:
      lib.nixWin.entry {
        kind = "file";
        option = [ "home" "file" name ];
        value = {
          path = file.target;
          contents = contentsOf file;
        };
      }
    ) (lib.filterAttrs (_: isKnown) files);

    errors = lib.mapAttrsToList (
      name: file:
      "home.file.\"${name}\" is made by a build (${file.source.name or (toString file.source)}), and nix-win builds nothing; give it a text or a source of your own, or turn off what sets it"
    ) (lib.filterAttrs (_: file: !isKnown file) files);

    notes = lib.mapAttrsToList (
      name: _: "home.file.\"${name}\".onChange is Bash, so it doesn't run on Windows"
    ) (lib.filterAttrs (_: file: file.onChange != "") files);
  };
}
