# nix-win

nix-darwin and Home Manager for Windows. Describe a PC in a Nix flake, and `win-rebuild` puts its files,
settings, services and apps (Scoop, winget, npm) in that state.

Not ready for use: `win-rebuild switch` applies files, variables, settings and apps, but has only run in tests so far.

nix-win needs no WSL. [nova-nix](https://github.com/Novavero-AI/nova-nix) reads the Nix code, and Home Manager's own modules
are loaded where they work on Windows.

## Try it

You need [mise](https://mise.jdx.dev/) and the Visual Studio C++ build tools.

```powershell
mise install
just build
cargo run --package win-rebuild -- dry-activate --flake ./example#example
```

This downloads nova-nix and the example's inputs, then lists what would change. It changes nothing.

How it fits together: [docs/architecture.md](docs/architecture.md).

This repo lives on [forge.solivan.dev](https://forge.solivan.dev/nightconcept/nix-win); GitHub has a copy.

## License

[MIT](LICENSE)
