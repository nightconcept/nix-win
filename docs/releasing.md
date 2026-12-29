# Releasing

1. Set `version` in `Cargo.toml` below `[workspace.package]`, run `just build` so that `Cargo.lock` has it too, and commit.
2. Run `just check` and `just e2e`.
3. Tag that commit `v<version>`, such as `v0.1.0`, and push the tag.

The `Release` workflow then runs the gate, builds the files and publishes them. It refuses a tag that isn't the version in
`Cargo.toml`, and never replaces a release that is out: make a new version instead.

| File | Is |
|---|---|
| `win-rebuild.exe` | The program, about 9 MB. It needs the Visual C++ runtime (`VCRUNTIME140.dll`), which `install.ps1` installs |
| `install.ps1` | The one of this repo, with the version and hash of that `win-rebuild.exe` written in |
| `nova-nix-<version>-windows-x64.zip` | The pinned nova-nix, unchanged. win-rebuild downloads it from its own release; this is a spare copy |
| `SHA256SUMS` | The hashes of the others |

## Without CI

`mise exec -- just release-build` makes the same files in `target\dist` with the pinned Rust. To install from them, copy the folder to the
PC and run its `install.ps1`: it takes the `win-rebuild.exe` beside it when that has the right hash, and downloads nothing for it.

## CI

`windows.yml` runs `just check` for main and for pull requests from this repo's own branches. The runner has no Scoop, so
the tests that copy one pass there without doing anything. Each night, and by hand, the `e2e` job brings a Scoop
and runs those tests and `just e2e`.

`just test` runs cargo through `scripts/cargo-test.sh`, which also fails when a test program is stopped before
its result. A virus scanner can end a program with exit code 0, which cargo takes for a pass.
