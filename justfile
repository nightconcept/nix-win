check: fmt lint test test-scripts

build:
    cargo build --workspace

# cargo-test.sh also fails when something, such as a virus scanner, ends a test program early.
test:
    sh scripts/cargo-test.sh --workspace

# Tests install.ps1 and the scripts for releases with stand-ins for every download and installer.
test-scripts:
    sh tests/cargo-test.sh
    powershell -NoProfile -ExecutionPolicy Bypass -File tests/run.ps1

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
