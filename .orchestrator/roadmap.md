# Roadmap

nix-win version 1. Phases and decisions: `~/git/home/docs/plans/nix-win.md`.

## In Progress

_None._

## Up Next

- **apps-in-switch**: Connect the app lists (Scoop, winget, Store, npm) to `switch`, rollback, restore, status and the dry run, through the `Apps` trait.
  - merge: allowed
  - needs: system, packages
- **home-desktop**: Scoop name map, VS Code extensions, startup entries (HKLM ones too), folder handler, taskbar pins, shortcuts, Explorer restart.
  - merge: allowed
  - needs: system, home-programs, apps-in-switch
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
