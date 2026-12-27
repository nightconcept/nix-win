{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.programs.powershell;

  code =
    description:
    mkOption {
      type = types.lines;
      default = "";
      inherit description;
    };

  # PowerShell ends a quoted text at any of these characters.
  quotes = [ "'" "‘" "’" "‚" "‛" ];
  quote = text: "'${lib.replaceStrings quotes (map (mark: mark + mark) quotes) text}'";

  # As a quoted text, code with a mistake in it fails alone. Written out, it would stop PowerShell
  # from reading any of the profile.
  block = text: "([scriptblock]::Create(${quote text}))";

  # A `throw` or a stray `break` would end the whole profile. Inside `try`, though, PowerShell
  # ends the code at every error; the trap lets it go on after those that aren't a `throw`.
  run =
    text:
    lib.optionalString (text != "") ''
      do { try { . ${
        block (text + "\ntrap { if ($_.Exception.WasThrownFromThrowStatement) { break } }")
      } } catch { Write-Error -ErrorRecord $_ -ErrorAction Continue } } while ($false)
    '';

  # An alias that is there already, such as PowerShell's own `gc`, would hide the function.
  removeAlias = name: "Remove-Alias -Name ${quote name} -Force -ErrorAction Ignore\n";
  # Without the scope, PowerShell takes the names `.`, `..` and `\` for a folder.
  function =
    name: body:
    removeAlias name
    + "Set-Item -LiteralPath ${quote "Function:global:${name}"} -Value ${block body} -Force\n";

  words = text: lib.filter lib.isString (builtins.split "[[:space:]]+" (lib.trim text));
  programOf = command: lib.head (words command);
  isOwnProgram = name: command: lib.toLower (programOf command) == lib.toLower name;
  ownNames = import ./powershell-names.nix;

  isStatement =
    command:
    builtins.match "(break|continue|do|exit|for|foreach|if|return|switch|throw|try|while)([^a-z0-9_.-].*)?" (
      lib.toLower command
    ) != null;

  alias =
    name: command:
    let
      text = lib.trim command;
      program = programOf text;
      rest = lib.removePrefix program text;
      # In `ls = "ls -Force"` the second `ls` is what it was without the alias, as in Bash.
      called =
        if isOwnProgram name text then
          ownNames.${lib.toLower name}
            or "& (Get-Command -Name ${quote program} -CommandType Application, Cmdlet, ExternalScript -TotalCount 1)"
        else
          program;
    in
    if lib.toLower text == lib.toLower name then
      ""
    else if isStatement text then
      function name text
    else if builtins.match "[A-Za-z0-9_.:/\\~-]+" text != null then
      removeAlias name + "Set-Alias -Name ${quote name} -Value ${quote text}\n"
    else
      function name "${called}${rest} @args";

  sameNames =
    option: names:
    map (group: "${option} has ${lib.concatStringsSep " and " group}, which are one name in PowerShell") (
      lib.filter (group: lib.length group > 1) (lib.attrValues (lib.groupBy lib.toLower names))
    );

  emptyName =
    option: names: lib.optional (lib.elem "" names) "${option} has an empty name";

  optionsByName = import ./powershell-options.nix;
  # PowerShell takes the start of an option for the whole one.
  isUnknownOption =
    program: word:
    let
      name = builtins.match "-([a-z-][^:]*)(:.*)?" (lib.toLower word);
      known = words optionsByName.${program} ++ [
        "confirm"
        "debug"
        "ea"
        "erroraction"
        "verbose"
        "whatif"
      ];
    in
    name != null && word != "--" && !(lib.any (lib.hasPrefix (lib.head name)) known);

  aliasErrors =
    name: command:
    let
      option = lib.showOption [ "programs" "powershell" "shellAliases" name ];
      program = lib.toLower (programOf command);
      unknown = lib.filter (isUnknownOption program) (
        words (lib.head (builtins.split "[|;&]" command))
      );
    in
    lib.optional (builtins.match "([]\"'($[{@,].*)?" (lib.trim command) != null)
      "${option} is '${command}', which isn't a command; to run what a variable or a text names, write `& ` before it"
    ++
      lib.optional
        (
          isOwnProgram name command
          && optionsByName ? ${program}
          && unknown != [ ]
        )
        "${option} is '${command}', but ${program} is PowerShell's ${ownNames.${program}}, which has no ${lib.head unknown}; for a program of that name write ${program}.exe";

  interactive =
    lib.concatStrings (lib.mapAttrsToList alias cfg.shellAliases)
    + run cfg.interactiveShellInit
    + lib.concatMapStrings run cfg.hooks;

  # PowerShell reads the profile for `pwsh -Command` and `pwsh script.ps1` too, and has nothing
  # that tells them from a session someone types in.
  isInteractive = ''
    & {
        if ($Host.Name -ne 'ConsoleHost') { return $true }
        $stays = $false
        $arguments = [Environment]::GetCommandLineArgs()
        for ($i = 1; $i -lt $arguments.Count; $i++) {
            if ($arguments[$i] -notmatch '^(--?|/)(.+)$') { return $stays }
            switch -Regex ($Matches[2]) {
                '^noni' { return $false }
                '^noe' { $stays = $true; break }
                '^(ea$|encodeda|config|cus|ep$|ex|if$|inp|o|settings|w)' { $i++; break }
                '^[cef]' { return $stays }
            }
        }
        $true
    }'';

  documents = config.xdg.userDirs.documents;
in
{
  options.programs.powershell = {
    enable = lib.mkEnableOption "PowerShell 7, with a profile that nix-win owns whole";
    shellInit = code "PowerShell code for every session.";
    interactiveShellInit = code "PowerShell code for interactive sessions.";
    hooks = mkOption {
      type = types.listOf types.lines;
      default = [ ];
      internal = true;
      description = "Code that runs after interactiveShellInit, each apart from the others.";
    };
    shellAliases = mkOption {
      type = types.attrsOf types.str;
      default = { };
      example = {
        g = "git";
        gaa = "git add --all";
      };
      description = "Aliases for interactive sessions, by name. A value has to be a command, with or without arguments, and what is typed after the alias follows it. A statement such as `exit` works too, but takes nothing after it.";
    };
    functions = mkOption {
      type = types.attrsOf types.lines;
      default = { };
      example.md5 = "Get-FileHash -Algorithm MD5 @args";
      description = "The bodies of functions, by name. A body can start with `param(...)`.";
    };
  };

  config = lib.mkMerge [
    {
      programs.powershell.shellAliases = config.home.shellAliases;
      nix-win.plan.notes = lib.optional (
        !cfg.enable && config.home.shellAliases != { }
      ) "home.shellAliases does nothing, since programs.powershell.enable is false";
    }
    (lib.mkIf cfg.enable {
      home.file."${
        if documents == null then "Documents" else documents
      }/PowerShell/Microsoft.PowerShell_profile.ps1".text =
        "# Written by nix-win from programs.powershell; an edit here is lost at the next switch.\n"
        + lib.concatStrings (lib.mapAttrsToList function cfg.functions)
        + run cfg.shellInit
        + lib.optionalString (interactive != "") "if (${isInteractive}) {\n${interactive}}\n";

      nix-win.plan.errors =
        sameNames "programs.powershell.functions" (lib.attrNames cfg.functions)
        ++ sameNames "programs.powershell.shellAliases" (lib.attrNames cfg.shellAliases)
        ++ emptyName "programs.powershell.functions" (lib.attrNames cfg.functions)
        ++ emptyName "programs.powershell.shellAliases" (lib.attrNames cfg.shellAliases)
        ++ lib.concatLists (lib.mapAttrsToList aliasErrors cfg.shellAliases);

      nix-win.plan.notes = lib.optional (cfg.shellAliases ? ".")
        "programs.powershell.shellAliases.\".\" runs only as `& '.'`, since PowerShell reads a `.` that is typed as its own operator";
    })
  ];
}
