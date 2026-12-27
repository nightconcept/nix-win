# Roadmap

nix-win version 1. Phases and decisions: `~/git/home/docs/plans/nix-win.md`.

## In Progress

- **system**: Wire `nix-win-system` into the plan and commands: options, one admin step, generations, status, restore, rollback, and a working `switch`.
  - merge: allowed
  - needs: core, system-lib

## Up Next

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

- **packages**: Wire `nix-win-packages` into the plan and commands: options, bucket pins from flake.lock, versions.json, `update-versions`.
  - merge: allowed
  - needs: core, packages-lib
  - blocked: 2026-12-27 The owner allowed one round and it is used: Windows' own lists decide. Both reviewers see one rare gap left (a second entry with another name and no folder). He chooses: a small fix, or land with it as a known limit.
  - resume: D:\git\nix-win.packages (packages)
