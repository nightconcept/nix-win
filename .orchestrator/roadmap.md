# Roadmap

nix-win version 1. Phases and decisions: `~/git/home/docs/plans/nix-win.md`.

## In Progress

- **packages-lib**: Standalone crate `crates/nix-win-packages`: Scoop, winget and npm operations with exact locked versions, holds, cleanup and keepData, all through a fakeable command runner.
  - merge: allowed
- **system-lib**: Standalone crate `crates/nix-win-system`: registry, services, features, tasks, Store apps, hibernation, startup entries, taskbar and the elevated helper, each with read, compare, apply and undo.
  - merge: allowed

## Up Next

- **home-programs**: Program configs that need only core: the PowerShell profile with starship, mise and zoxide hooks, Home Manager's YAML configs such as gh, VS Code settings, and config files placed where Windows programs read them.
  - merge: allowed
  - needs: core
- **system**: Wire `nix-win-system` into the plan and commands: options, one admin step, generations, status, restore, rollback, and a working `switch`.
  - merge: allowed
  - needs: core, system-lib
- **packages**: Wire `nix-win-packages` into the plan and commands: options, bucket pins from flake.lock, versions.json, `update-versions`.
  - merge: allowed
  - needs: core, packages-lib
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

_None._
