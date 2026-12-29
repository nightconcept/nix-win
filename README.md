# nix-win

nix-darwin and Home Manager for Windows. Describe a PC in a Nix flake, and `win-rebuild` puts its files,
settings, services and apps (Scoop, winget, npm) in that state.

nix-win needs no WSL. [nova-nix](https://github.com/Novavero-AI/nova-nix) reads the Nix code, and Home Manager's own modules
are loaded where they work on Windows.

## Status

Not ready for use. A switch, `restore`, rollbacks and `install.ps1` have only run in tests so far, never on a real PC.
Startup entries, taskbar pins and another file manager can't be set yet.

## Quick start

Write a flake as in [Getting started](docs/getting-started.md), and download `install.ps1` from a
[release](https://forge.solivan.dev/nightconcept/nix-win/releases). In Windows PowerShell, not as administrator:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Flake https://example.com/me/dotfiles -HostName desk
```

It installs what is missing, lists what would change, and asks before it changes that.

To try nix-win from its source, without a change to the PC:

```powershell
mise install
just build
cargo run --package win-rebuild -- dry-activate --flake ./example#example
```

## Requirements

- Windows 11 on x64
- Another machine with Nix (Linux, macOS or WSL), to write `flake.lock`
- To build: [mise](https://mise.jdx.dev/), Git and the Visual Studio C++ build tools

## Docs

- [Getting started](docs/getting-started.md): a first flake, `install.ps1`, the commands, updates
- [Options](docs/options.md): what nix-win has besides Home Manager's options
- [What differs from upstream](docs/upstream.md)
- [Undo and repair](docs/undo.md): removal, rollback, `restore`, and what to do when a switch stops
- [Architecture](docs/architecture.md) and [Releasing](docs/releasing.md), for work on nix-win itself

This repo lives on [forge.solivan.dev](https://forge.solivan.dev/nightconcept/nix-win); GitHub has a copy.

## Credits

- [nova-nix](https://github.com/Novavero-AI/nova-nix) evaluates the config and applies the user's files, variables and most settings.
- [Home Manager](https://github.com/nix-community/home-manager) gives the user's options, and [nix-darwin](https://github.com/nix-darwin/nix-darwin)
  is the model for the system's.

## License

[MIT](LICENSE)
