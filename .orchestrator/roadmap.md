# Roadmap

nix-win version 1. Phases and decisions: `~/git/home/docs/plans/nix-win.md`.

## In Progress

## Up Next

- **core**: Workspace, flake.lock reader and input fetcher, pinned nova-nix, evaluation through our modules and real Home Manager, plan format, `win-rebuild build`, `check` and `dry-activate` with the user's part handed to `nova-nix pc`.
  - merge: allowed
- **bucket**: Private `scoop-bucket` repo with Arke, Ghostty, NEO and Ember, tested under a throwaway Scoop root.
  - kind: bucket
  - merge: allowed
- **system**: Machine side: registry, services, features, tasks, Store apps, hibernation, one admin step, generations, status, restore, rollback.
  - merge: allowed
  - needs: core
- **packages**: Scoop, winget and npm appliers with locked versions, holds, cleanup, keepData and `update-versions`.
  - merge: allowed
  - needs: core
- **home-desktop**: Home results, Scoop name map, `programs.powershell`, VS Code extensions, startup entries, folder handler, taskbar pins, Explorer restart.
  - merge: allowed
  - needs: system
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
