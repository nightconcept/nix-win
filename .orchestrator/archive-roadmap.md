# Archive

- 2026-12-26 **bucket**: Built the private Scoop bucket with Arke, Ghostty, NEO and Ember at pinned versions, tested in a throwaway Scoop root; landed at scoop-bucket 2ca98f0. Not yet run: a real token download and Ember's real updater.
- 2026-12-26 **core**: Built the core: locked flake inputs, pinned nova-nix, real Home Manager modules, a versioned plan, and win-rebuild build, check and dry-activate; landed at nix-win fca05a9 after two review rounds.
- 2026-12-26 **packages-lib**: Built the Scoop, winget and npm engine: exact locked versions and bucket commits, holds, cleanup and keepData, a token for one download, with real-Scoop tests that cannot touch the PC (b5f753d). (b5f753dd560c18e2db5d3e164ed0d6b12e94c5e3)
- 2026-12-27 **system-lib**: Built nix-win-system: registry, services, features, tasks, Store apps, startup, taskbar and the elevated helper, with undo that leaves what others changed; landed at 285c782e30 with both seats' approval. The elevated step, live writes and an Explorer restart have never run for real. (285c782e30c2adea9bd4928fe2db6f65f135cbe8)
- 2026-12-27 **home-programs**: Built the PowerShell profile with hooks and aliases, Home Manager's YAML configs, and files where Windows programs read them; landed at 49af7ddc8c. Rare alias forms with a redirection are documented limits by the owner's choice. (49af7ddc8c298b3352b2fd0c7a971317dcef5229)
