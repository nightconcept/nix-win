# Home Manager links built extensions into the editor's folder. The plan names them instead, since
# the editor can install its own Windows build.
{ config, lib, ... }:
let
  editors = lib.filterAttrs (name: _: config.programs.${name}.enable) (import ./editors.nix);

  extensionFiles =
    name: editor:
    let
      cfg = config.programs.${name};
      others = lib.removeAttrs cfg.profiles [ "default" ];
      folder = "${editor.folder}/extensions";
    in
    (
      if cfg.mutableExtensionsDir && others == { } then
        [ "${folder}/.extensions-immutable.json" ]
        ++ lib.concatMap (profile: map (extension: "${folder}/${idOf extension}") profile.extensions) (
          lib.attrValues cfg.profiles
        )
      else
        [ folder ]
    )
    ++ map (
      profile: "${config.xdg.configHome}/${editor.name}/User/profiles/${profile}/extensions.json"
    ) (lib.attrNames others);

  idOf =
    extension:
    extension.vscodeExtUniqueId
      or (throw "the extension ${lib.getName extension} has no identifier (vscodeExtUniqueId)");

  entries =
    editor:
    lib.concatLists (
      lib.mapAttrsToList (
        profile: settings:
        map (
          extension:
          lib.nixWin.entry {
            kind = "editorExtension";
            option = [ "programs" editor "profiles" profile "extensions" ];
            value = {
              inherit editor profile;
              id = idOf extension;
              inherit (extension) version;
            };
          }
        ) settings.extensions
      ) config.programs.${editor}.profiles
    );
in
{
  nix-win = {
    files.handled = lib.concatLists (lib.mapAttrsToList extensionFiles editors);
    plan.entries = lib.concatMap entries (lib.attrNames editors);
  };
}
