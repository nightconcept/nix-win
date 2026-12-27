# Archive

- 2026-12-26 **bucket**: Built the private Scoop bucket with Arke, Ghostty, NEO and Ember at pinned versions, tested in a throwaway Scoop root; landed at scoop-bucket 2ca98f0. Not yet run: a real token download and Ember's real updater.
- 2026-12-26 **core**: Built the core: locked flake inputs, pinned nova-nix, real Home Manager modules, a versioned plan, and win-rebuild build, check and dry-activate; landed at nix-win fca05a9 after two review rounds.
- 2026-12-26 **packages-lib**: Built the Scoop, winget and npm engine: exact locked versions and bucket commits, holds, cleanup and keepData, a token for one download, with real-Scoop tests that cannot touch the PC (b5f753d). (b5f753dd560c18e2db5d3e164ed0d6b12e94c5e3)
