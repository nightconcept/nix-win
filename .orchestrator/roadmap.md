# Roadmap

nix-win version 1. Phases and decisions: `~/git/home/docs/plans/nix-win.md`.

## In Progress

- **packages**: Wire `nix-win-packages` into the plan and commands: options, bucket pins from flake.lock, versions.json, `update-versions`.
  - merge: allowed
  - needs: core, packages-lib

## Up Next

- **system**: Wire `nix-win-system` into the plan and commands: options, one admin step, generations, status, restore, rollback, and a working `switch`.
  - merge: allowed
  - needs: core, system-lib
- **home-desktop**: Scoop name map, VS Code extensions, startup entries (HKLM ones too), folder handler, taskbar pins, shortcuts, Explorer restart.
  - merge: allowed
  - needs: system, home-programs
- **celes-config**: dotfiles declares everything Yuki declares today for celes and vivi, on a local branch, and the dry run on celes is explained line by line.
  - kind: dotfiles
  - merge: allowed
  - needs: packages, home-desktop, bucket
- **bootstrap**: `install.ps1`, user docs, CI, release build.
  - merge: allowed
  - needs: packages, home-desktop
- **cutover**: Danny reads the dry run on celes and starts the first real switch.
  - kind: cutover
  - needs: celes-config, bootstrap

## Blocked

- **home-programs**: Program configs that need only core: the PowerShell profile with starship, mise and zoxide hooks, Home Manager's YAML configs such as gh, VS Code settings, and config files placed where Windows programs read them.
  - merge: allowed
  - needs: core
  - blocked: 2026-12-27 stuck 3 times; last at review: repeated round 4 past 2 free: Both older findings are closed. A PowerShell alias whose value writes to a file now prints instead and leaves the file empty, a regression of the last commit.
  - resume: D:\git\nix-win.home-programs (home-programs)
