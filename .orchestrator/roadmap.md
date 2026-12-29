# Roadmap

nix-win version 1. Phases and decisions: `~/git/home/docs/plans/nix-win.md`.

## In Progress

_None._

## Up Next

- **home-desktop**: Startup entries (HKLM ones too), folder handler, taskbar pins and Start menu shortcuts work in `switch`, with the Explorer restart; core test time back within 10%.
  - merge: allowed
  - needs: system, home-programs, apps-in-switch
- **celes-config**: dotfiles declares everything Yuki declares today for celes and vivi, on a local branch, and the dry run on celes is explained line by line.
  - kind: dotfiles
  - merge: allowed
  - needs: packages, home-desktop, bucket
- **bootstrap**: `install.ps1`, user docs, CI, release build.
  - merge: allowed
  - needs: packages, apps-in-switch
- **cutover**: Danny reads the dry run on celes and starts the first real switch.
  - kind: cutover
  - needs: celes-config, bootstrap

## Blocked

_None._
