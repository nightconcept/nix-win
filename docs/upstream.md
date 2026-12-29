# What differs from upstream

nix-win uses the names and the behaviour of nix-darwin and Home Manager where Windows allows it. These are the exceptions.

| Upstream | nix-win |
|---|---|
| Files are links to the Nix store | Files are copies. There is no store. You can edit one, but the next switch then stops and names it |
| A file in the way stops the switch, or is renamed with `-b` | It is replaced, and what was there is kept |
| `home.packages` installs from nixpkgs | It installs the Scoop app of that name, at the version of the locked bucket and not nixpkgs' version. nixpkgs only gives the name. A package that nix-win knows no app for stops the build, which says what to set |
| Files can be built | Nothing is built. Text, TOML, JSON and plain files work. A file that needs a build stops the build and is named |
| `home.activation` runs | It is Bash, so it never runs. Your own entries stop the build: use `windows.activation`. Home Manager's own are skipped and listed |
| `systemd.user`, `launchd` | They stop the build when you set one |
| Homebrew installs the newest version | Every version is locked, in `flake.lock` or your versions file |
| `system.defaults` keeps a value that you drop | It goes back to what it was before nix-win |
| Homebrew's `zap` | The same for Scoop, and `scoop.keepData` protects an app. A rollback never zaps, but what a zap deleted doesn't come back, and a winget or Windows uninstaller may delete data by itself |
| Rolling back leaves Homebrew's apps alone | A rollback also brings the apps back to the older generation, except Store apps that `windows.removeApps` removed |
| `darwin-rebuild` writes `flake.lock` | `win-rebuild` never does, so you need Nix on another machine |
| Several users in `home-manager.users` | One: the user who runs win-rebuild |
| Activation scripts are Bash | They are PowerShell |

win-rebuild also has commands that darwin-rebuild doesn't: `dry-activate`, `status`, `restore` and `update-versions`.

More to know when you share Home Manager modules between systems:

- `pkgs.stdenv.hostPlatform.isWindows` is true here.
- `windows.*`, `programs.powershell` and nix-win's other options don't exist on your other systems. Keep them in a file
  that only Windows imports: `mkIf` doesn't help, since Nix refuses an unknown option even in a branch that is off.
- `home.sessionVariablesExtra` and the like are Bash. Setting them stops the build.
- A path for Windows is written `"C:/Users/me"` or with doubled backslashes.
- The flake can only have inputs from GitHub, GitLab, Git, a tarball or a path.

[nova-nix](https://github.com/Novavero-AI/nova-nix) evaluates the config, and not Nix itself. win-rebuild downloads
the version it was made for and checks its hash. If something evaluates on your other machines and fails here, that is
a likely reason.
