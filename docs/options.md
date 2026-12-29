# Options

What nix-win has besides Home Manager's own options. An option that you don't set leaves the PC as it is.

- [The system](#the-system), in the modules of `windowsSystem`
- [The user](#the-user), in `home-manager.users.<name>`, with [the desktop](#the-desktop)
- [Not there yet](#not-there-yet)

## The system

### Settings of Windows

Each of these in `system.defaults` is `true`, `false` or not set:

| Group | Options |
|---|---|
| `explorer` | `showFileExtensions`, `showCopilotButton`, `classicContextMenu` |
| `start` | `trackPrograms`, `showRecommendations`, `showAccountNotifications`, `showHibernate` |
| `search` | `bing`, `suggestions` |
| `ads` | `suggestions`, `installSuggestedApps` |
| `privacy` | `advertisingId`, `tailoredExperiences`, `onlineSpeech`, `inkingAndTyping`, `telemetry`, `feedbackRequests`, `activityHistory`, `location`, `mapUpdates`, `copilot`, `recall` |
| `storageSense` | `enable` |
| `gameBar` | `recording` |
| `uac` | `promptAdministrators`, `dimDesktop` |

`false` turns the thing off: `privacy.telemetry = false` sends less. `modules/system/defaults.nix` says what each one is and
which registry values it writes. Think before you set `uac.promptAdministrators = false`: any program you start can then
take administrator rights without a question.

For anything else, give the registry values. `CustomUserPreferences` is below `HKEY_CURRENT_USER` and
`CustomSystemPreferences` below `HKEY_LOCAL_MACHINE`:

```nix
system.defaults.CustomUserPreferences."Software\\Example" = {
  Number = 1;                      # a DWORD; true and false are 1 and 0
  Text = "x";                      # an SZ, or an EXPAND_SZ with a %VARIABLE% in it
  List = [ "a" "b" ];              # a MULTI_SZ
  Bytes = { type = "binary"; value = "00ff"; };
  Gone.type = "absent";            # the value is removed
};
```

The other types for `{ type; value; }` are `expandString` and `qword`.

### Services, tasks and features

```nix
{
  services.Spooler.startupType = "disabled";     # or automatic, automaticDelayedStart, manual
  services.Spooler.running = false;              # start or stop it too; leave it out to do neither

  scheduledTasks."\\Microsoft\\Windows\\Example".enable = false;   # one that is there
  scheduledTasks."\\Backup" = {                                    # one that nix-win makes
    program = "C:\\Tools\\backup.exe";
    arguments = "--quiet";
    triggers = [ { type = "daily"; at = "18:00"; } ];
  };

  windows.optionalFeatures.Containers-DisposableClientVM = true;
  windows.removeApps = [ "Microsoft.BingNews" ];                   # Store apps
  power.hibernate = false;

  environment.variables.EXAMPLE = "for every user";
  environment.systemPath = [ "C:\\Tools" ];

  # PowerShell, run as administrator at the end of each switch, so each switch then asks for permission.
  system.activationScripts.example.text = "'hello'";
}
```

- **`windows.removeApps` can't be undone.** It uninstalls the Store app, with its data, and Windows no longer installs it for new users.
  A rollback, `restore` or taking the name out again doesn't bring it back: get the app from the Store.
- A service that the PC doesn't have is left out.
- A task runs as you. It can also have `workingDirectory`, `description`, and `runLevel = "highest"` to run as administrator
  without a prompt. The other triggers are `{ type = "logon"; }`, `{ type = "weekly"; at = "18:00"; days = [ "monday" ]; }` and
  `{ type = "every"; minutes = 30; }`.

### Apps

Scoop, winget and npm are shaped like nix-darwin's `homebrew`. Each has `enable` and `onActivation.cleanup`, which says
what a switch does with apps that aren't declared:

| `cleanup` | Apps that aren't declared |
|---|---|
| `"none"` (default) | Stay |
| `"uninstall"` | Are uninstalled, **also those from before nix-win** |
| `"zap"` (Scoop only) | Are uninstalled, and their saved data is deleted |

With no app declared, cleanup removes nothing. The dry run names each app that goes.

```nix
{ inputs, ... }:
{
  scoop = {
    enable = true;
    buckets.main = inputs.scoop-main;             # an input with flake = false
    apps = [
      "main/7zip"
      { name = "main/nodejs-lts"; hold = true; }  # keep the installed version
    ];
    onActivation.cleanup = "zap";
    keepData = [ "vscode" ];                      # apps whose data zap leaves alone
    names.wezterm = "extras/wezterm";             # the Scoop app for a package in home.packages
    names.less = null;                            # install nothing for this one
    tokenFiles."forge.example.org" = "C:/Users/me/.config/forge/token";
  };

  nix-win.versionsFile = ./versions.json;         # written by win-rebuild update-versions

  winget = {
    enable = true;
    packages = [
      "Mozilla.Firefox"
      { id = "Valve.Steam"; selfUpdating = true; }   # a newer version is left alone
      { id = "9NBLGGH4NNS1"; source = "msstore"; }   # has no version to lock
    ];
    absent = [ "Microsoft.Teams" ];               # uninstall it if it is there
  };

  npm = {
    enable = true;
    packages = [ "prettier" ];
  };
}
```

- Add a bucket for each `bucket/app` that you name, also for the apps of `home.packages`.
- `tokenFiles` names a file with the token for a host whose downloads need one. Write the path as text in quotes: a Nix
  path would be copied. The token itself is in neither the plan nor any message.
- A winget or npm app needs its version in the versions file. After you add one, run `win-rebuild update-versions` and commit
  the file. Only apps from `msstore` need none.
- npm comes with Node, so declare Node too, for example from Scoop. With Scoop's Node, npm's packages belong to that Node:
  they go when it goes.
- npm 12 doesn't run the install scripts of packages. nix-win names each package that this concerns, with the command to
  run them.
- Scoop's own version isn't locked.

### The rest

| Option | Is |
|---|---|
| `system.stateVersion` | `1` |
| `users.users.<name>.home` | Your profile folder, if it isn't `C:/Users/<name>` |
| `nixpkgs.config`, `nixpkgs.overlays` | As in nix-darwin |

## The user

Home Manager's `home.file`, `xdg.configFile`, `home.packages`, `home.sessionVariables`, `home.sessionPath`,
`home.shellAliases` and `programs.*` work as you know them, with the differences in
[What differs from upstream](upstream.md). nix-win adds these:

```nix
{
  programs.powershell = {
    enable = true;                                # PowerShell 7's profile, which nix-win then owns whole
    shellInit = "$env:EXAMPLE = 1";               # every session
    interactiveShellInit = "Set-PSReadLineOption -EditMode Emacs";
    shellAliases.gs = "git status";               # home.shellAliases come here too
    functions.mkcd = "param($path) mkdir $path; Set-Location $path";
  };

  # PowerShell, run as you at the end of each switch.
  windows.activation.example = "'hello'";

  # For a program that reads another place on Windows. Both are below your profile. null: it is right as it is.
  windows.fileLocations.".config/btop" = "scoop/persist/btop";
}
```

- starship, mise and zoxide are hooked into the profile when they are enabled. `enablePowerShellIntegration = false` in
  `programs.starship`, `programs.mise` or `programs.zoxide` turns that off.
- nix-win knows where VS Code, Helix, Neovim and some others read their files on Windows. For a file below `.config` that it knows nothing
  of, the build says so and leaves it there.

### The desktop

**Startup entries.** `startup.<name>` is what starts when you sign in, by its name in the registry or one that you choose:

```nix
{
  startup.Arke.command = "\"C:\\Tools\\arke.exe\" --background";    # an entry of your own
  startup.Steam.enable = false;                                     # one that is there, turned off
  startup.Updater = { enable = false; from = "hklm32"; };           # one for every user of the PC
}
```

`from` says where the entry is in the registry: `"hkcu"` (default) is yours alone, `"hklm"` and `"hklm32"` are for every user, from
64-bit and 32-bit programs. The last two need an administrator and can only be turned on or off. nix-win doesn't look whether
the program of a command is there: Windows then starts nothing. If an entry that you turn off isn't there, the switch says so.

**Shortcuts in the Start menu:**

```nix
startMenu.shortcuts.Arke = {
  target = "C:/Tools/arke.exe";
  appId = "Koimsurai.Arke.7c2e6790a9f90911";     # only for a program that gives its windows an ID
};
```

With the `appId`, a pin of the shortcut and the program's windows share one button on the taskbar. The shortcut is made also when
its program is missing.

**Taskbar pins,** in order. The list takes the place of the pins that you have:

```nix
taskbar.pins = [
  "308046B0AF4A39CB"                                                        # an app ID, from Get-StartApps
  "%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Arke.lnk"           # a shortcut, or an .exe
  { target = "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"; generation = 2; }
];
```

- You can still pin and unpin by hand. An app that you unpin stays away until you raise its `generation`.
- Windows 11 24H2 needs update KB5060829 for this, and 23H2 needs KB5060826.
- While the program of one pin is missing, no pin changes. The switch does the rest and names that pin: install its app or take
  the pin out of the list.
- The pins need an administrator once.

**The program that opens folders:**

```nix
shell.fileManager = "C:/Tools/arke.exe";
```

While that program is missing, folders open in what opened them before, or in File Explorer, and the switch names it.

**Explorer restarts** once at the end of a switch that changes the pins. While a folder window is open it doesn't, and the switch
says so: close every folder window and switch again. The new pins show after that.

To undo any of these, take it out of the config; [Undo and repair](undo.md) says what happens to pins that you changed since. The
details and limits are in [Architecture](architecture.md#what-it-cant-do).

## Not there yet

- The extensions of VS Code and its relatives are read from Home Manager's options and listed, but not installed.
