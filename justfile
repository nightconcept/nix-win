check: fmt lint test test-scripts

build:
    cargo build --workspace

# cargo-test.sh also fails when something, such as a virus scanner, ends a test program early.
test *args="--workspace":
    sh scripts/cargo-test.sh {{ args }}

# Tests install.ps1 and the scripts of this repo with stand-ins for every download and installer.
# Windows PowerShell finds the wrong modules with the PSModulePath of a PowerShell 7 that started this.
test-scripts:
    sh tests/cargo-test.sh
    env -u PSModulePath powershell -NoProfile -ExecutionPolicy Bypass -File tests/run.ps1
    pwsh -NoProfile -File tests/publish-release.ps1
    pwsh -NoProfile -File tests/workflows.ps1

fmt:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets -- -D warnings

# Runs the real nova-nix on example/, and switches with a copy of this PC's Scoop. The first run downloads nixpkgs.
e2e:
    sh scripts/cargo-test.sh --package win-rebuild --test e2e --test e2e_packages --test e2e_system --test switch -- --ignored

# Reads this PC's packages and settings and prints what differs; changes nothing.
smoke:
    sh scripts/cargo-test.sh --package nix-win-packages --test smoke -- --ignored --nocapture
    sh scripts/cargo-test.sh --package nix-win-system -- --ignored --nocapture

# Makes the files of a release, without publishing them. For the pinned Rust: mise exec -- just release-build
release-build *tag:
    pwsh -NoProfile -File scripts/release-build.ps1 {{ tag }}
