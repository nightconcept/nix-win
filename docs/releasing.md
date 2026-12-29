# Releasing

1. Set `version` in `Cargo.toml` below `[workspace.package]`, run `just build` so that `Cargo.lock` has it too, and commit.
2. Run `just check` and `just e2e`.
3. Tag that commit `v<version>`, such as `v0.1.0`, and push the tag.

The `Release` workflow then runs the gate, builds the files and publishes them. It refuses a tag that isn't the version in
`Cargo.toml` and a build without exactly the files below, and never replaces a release that is out: make a new version instead.

| File | Is |
|---|---|
| `win-rebuild.exe` | The program, about 9 MB. It needs the Visual C++ runtime (`VCRUNTIME140.dll`), which `install.ps1` installs |
| `install.ps1` | The one of this repo, with the version and hash of that `win-rebuild.exe` written in |
| `nova-nix-<version>-windows-x64.zip` | The pinned nova-nix, unchanged. win-rebuild downloads it from its own release; this is a spare copy |
| `SHA256SUMS` | The hashes of the others |

## Without CI

`mise exec -- just release-build` makes the same files with the pinned Rust, in `dist` below cargo's target folder. That is `target\dist`
unless you gave cargo another one; the last line names it. To install from them, copy the folder to the PC and run its `install.ps1`: it
takes the `win-rebuild.exe` beside it when that has the right hash, and downloads nothing for it.

## CI

`windows.yml` runs `just check` for each push to main that touches the code. No pull request starts it: the repo is public and the
runner is ours. Start it by hand for a branch. The runner has no Scoop, so the tests that copy one pass there without doing
anything. Each night, and by hand, the `e2e` job brings a Scoop and runs those tests and `just e2e`.

The runner gives the job's token, which can write to this repo, to every step. In `windows.yml` and `release.yml` two use it: the one that publishes, and
`actions/checkout`, which doesn't start without a token. `persist-credentials: false` keeps it out of the clone's Git settings
afterwards. Every other step takes it out of its environment before it starts anything, with `scripts/remove-token.ps1`.

What the runner runs is pinned. To update one, change it here:

| What | Pinned by | In |
|---|---|---|
| `actions/checkout` | Commit | `.forgejo/workflows/` |
| mise | Version and SHA-256 | `scripts/ci-toolchain.ps1` |
| Rust and just | Version | `.mise.toml` |
| Visual C++ build tools | Version of the Chocolatey package, which has the hash of Microsoft's installer | `scripts/ci-toolchain.ps1` |
| Scoop, for `e2e` | Commit | `.forgejo/workflows/windows.yml` |

Two things stay open there: Microsoft's installer picks the build tools' components itself, and Chocolatey takes the newest of the packages
that this one needs. A runner that has build tools keeps them.

`just test` runs cargo through `scripts/cargo-test.sh`, which also fails when a test program doesn't end with its result. A
virus scanner can end a program with exit code 0, which cargo takes for a pass.
