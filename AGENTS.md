# nix-win

A nix-darwin and Home Manager for Windows, built on nova-nix. Replaces Yuki.
The plan and every decision: `~/git/home/docs/plans/nix-win.md`. Read it before you change behaviour.

## Commands

`just build`, `just test`, `just check` (fmt, clippy with warnings denied, tests, script tests). Run `just check` before each commit.
`just test-scripts` tests `install.ps1` and `scripts/` with stand-ins, in Windows PowerShell and PowerShell 7. `install.ps1` stays
ASCII and works in both. `just release-build` makes the files of a release: [docs/releasing.md](docs/releasing.md), which has CI too.
`just e2e` runs the real nova-nix on `example/` with pinned inputs, and `win-rebuild` with a copy of this PC's Scoop in a
temporary folder; run it when you change Nix modules, fetching, the plan or how a switch handles apps.

How it fits together, the plan format and how to add a kind: [docs/architecture.md](docs/architecture.md).
For users: [docs/getting-started.md](docs/getting-started.md), `options.md`, `upstream.md` and `undo.md` beside it. Change them with the options
and commands they name.

## Rules

- nova-nix (pinned version and SHA-256) does all Nix parsing and evaluation. It applies the user's files,
  variables, Path and most HKCU values through `nova-nix pc`. nix-win applies the rest.
- Take no code from other Windows Nix tools (winpkgs, nix-windows): they have no licence. Yuki
  (`~/git/yuki`, MIT, ours) is the source to copy from.
- Tests never touch the real PC: temporary folders, `HKCU\Software\nix-win-test-<random>`, fake package
  managers, dry runs. No test installs, removes, elevates, restarts Explorer or writes outside those.
- `win-rebuild switch` is never run against this PC by an agent. Only Danny starts the first real switch.
- Never print credentials, tokens or remote URLs that hold them.
- Conventional Commits.
