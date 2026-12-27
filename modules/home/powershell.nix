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

  # An alias that is there already, such as PowerShell's own `gc`, would hide the function. It goes
  # last, since the first use of Set-Item brings in more of them, such as `gcb`.
  removeAlias = name: "Remove-Alias -Name ${quote name} -Force -ErrorAction Ignore\n";
  # Without the scope, PowerShell takes the names `.`, `..` and `\` for a folder.
  function =
    name: body:
    "Set-Item -LiteralPath ${quote "Function:global:${name}"} -Value ${block body} -Force\n"
    + removeAlias name;

  words = text: lib.filter lib.isString (builtins.split "[[:space:]]+" (lib.trim text));
  programOf = command: lib.head (builtins.split "[[:space:];|&]" command);
  isOwnProgram = name: command: lib.toLower (programOf command) == lib.toLower name;

  isStatement =
    command:
    builtins.match "(break|continue|do|exit|for|if|return|switch|throw|try|while)([^a-z0-9_.-].*)?|foreach[[:space:]]*[(].*" (
      lib.toLower command
    ) != null;

  # The commands that PowerShell has before the profile makes aliases of the same names. A profile
  # that is loaded again must not find those.
  keepOwnCommands = ''
    if (!$global:nixWinOwn) {
    Import-Module Microsoft.PowerShell.Management, Microsoft.PowerShell.Utility
    $global:nixWinOwn = @{}
    Get-ChildItem Function:, Alias: | ForEach-Object { $global:nixWinOwn[$_.Name] = $_.ResolvedCommand ?? $_ }
    }
  '';

  # What is left of a command line without its texts, blocks and parts in round brackets.
  bare =
    text:
    let
      quoted = "`.|\"([^\"`]|`.)*\"|'[^']*'";
      between = open: close: "[${open}](${quoted}|[^${open}${close}\"'`])*[${close}]";
    in
    lib.concatStrings (
      lib.filter lib.isString (builtins.split "${quoted}|${between "{" "}"}|${between "(" ")"}" text)
    );

  # A pipeline is stepped through, so that input reaches it as it arrives and a program with nothing
  # piped to it keeps the console. PowerShell can't step through several, and one that is stepped
  # through leaves the files it redirects to empty.
  # The `??` leaves the variable empty when the pipeline fails to begin.
  call =
    choice: text:
    let
      # An option at the end can take its value from what is typed, but only as a part of $args.
      ends = builtins.match "(.*[[:space:]])(-[A-Za-z][A-Za-z0-9]*)" text;
      command = if ends == null then text else lib.head ends;
      begin =
        choice + lib.optionalString (ends != null) "$args = & { , $args } ${lib.last ends} @args\n";
    in
    if builtins.match ".*(;|&&|[|][|]|\n|>).*" (bare command) != null then
      ''
        ${begin}if ($MyInvocation.ExpectingInput) { $input | ${command} @args
        } else { ${command} @args
        }
      ''
    else
      ''
        begin {
        $nixWinPipeline = $null
        ${begin}$nixWinSteps = { ${command} @args
        }.GetSteppablePipeline($MyInvocation.CommandOrigin, $args)
        $nixWinPipeline = ''${nixWinSteps}?.Begin($MyInvocation.ExpectingInput, $ExecutionContext) ?? $nixWinSteps
        }
        process { ''${nixWinPipeline}?.Process($_) }
        end { ''${nixWinPipeline}?.End() }
        clean { ''${nixWinPipeline}?.Clean() }
      '';

  optionsOf =
    command:
    lib.filter (word: lib.hasPrefix "-" word && word != "--") (
      words (lib.head (builtins.split "[|;&]" (bare command)))
    );

  # In `ls = "ls -Force"` the second `ls` is what it was without the alias, as in Bash: PowerShell's
  # own command if that has every option by its full name, and otherwise the program.
  callOwnName =
    name: text:
    let
      program = programOf text;
      rest = lib.removePrefix program text;
      options = map (option: quote (lib.head (builtins.match "-([^:]*).*" option))) (optionsOf rest);
      # Some options, such as `-File`, are there only for a path on a drive. Not every command takes a path.
      choice = ''
        $nixWinCommand = $global:nixWinOwn[${quote name}]
        $nixWinOptions = @($nixWinCommand.Parameters.Keys; try { $ExecutionContext.InvokeCommand.GetCommand($nixWinCommand.Name, 'Cmdlet', @($HOME)).Parameters.Keys } catch { })
        if (!$nixWinCommand -or @(${lib.concatStringsSep ", " options}).Where({ $_ -notin $nixWinOptions })) {
        $nixWinCommand = $ExecutionContext.InvokeCommand.GetCommand(${quote program}, 'Application, Cmdlet, ExternalScript')
        }
        if (!$nixWinCommand) {
        ${
          if words text == [ "mkdir" "-p" ] then
            "$nixWinCommand = { [CmdletBinding(SupportsShouldProcess)] param([switch]$p, [Parameter(ValueFromRemainingArguments)]$Path) New-Item -ItemType Directory -Force -Path ($Path | ForEach-Object { $_ }) }"
          else
            "throw ${quote "the alias ${name} is '${text}', which needs a program named ${program}, and none is on Path"}"
        }
        }
      '';
      # Set-Item would change the function that `keepOwnCommands` kept.
      removeFunction = lib.optionalString (
        builtins.match "[./\\]*" name == null
      ) "Remove-Item -LiteralPath ${quote "Function:${name}"} -Force -ErrorAction Ignore\n";
    in
    removeFunction + function name (call choice "& $nixWinCommand${rest}");

  alias =
    name: command:
    let
      text = lib.trim command;
    in
    if lib.toLower text == lib.toLower name then
      ""
    else if isStatement text then
      function name text
    else if builtins.match "[A-Za-z0-9_.:/\\~-]+" text != null then
      removeAlias name + "Set-Alias -Name ${quote name} -Value ${quote text}\n"
    else if isOwnProgram name text then
      callOwnName name text
    else
      # Without the `&`, PowerShell reads its alias `foreach` as a keyword.
      function name (call "" (lib.optionalString (lib.toLower (programOf text) == "foreach") "& " + text));

  sameNames =
    option: names:
    map (group: "${option} has ${lib.concatStringsSep " and " group}, which are one name in PowerShell") (
      lib.filter (group: lib.length group > 1) (lib.attrValues (lib.groupBy lib.toLower names))
    );

  emptyName =
    option: names: lib.optional (lib.elem "" names) "${option} has an empty name";

  aliasErrors =
    name: command:
    lib.optional (builtins.match "([]\"'($[{@,].*)?" (lib.trim command) != null)
      "${lib.showOption [ "programs" "powershell" "shellAliases" name ]} is '${command}', which isn't a command; to run what a variable or a text names, write `& ` before it";

  interactive =
    lib.optionalString (cfg.shellAliases != { }) keepOwnCommands
    + lib.concatStrings (lib.mapAttrsToList alias cfg.shellAliases)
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
      description = "Aliases for interactive sessions, by name. A value has to be a command, with or without arguments, and what is typed after the alias follows it. A statement such as `exit` works too, but takes nothing after it. Raw bytes between two programs don't survive an alias with arguments, since PowerShell's functions pass on text and objects.";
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
