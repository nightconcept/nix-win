check: fmt lint test

build:
    cargo build --workspace

test:
    cargo test --workspace

fmt:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets -- -D warnings

# Runs the real nova-nix on example/. The first run downloads nixpkgs.
e2e:
    cargo test --package win-rebuild --test e2e -- --ignored
