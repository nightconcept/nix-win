check: fmt lint test

build:
    cargo build --workspace

test:
    cargo test --workspace

fmt:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets -- -D warnings

# Runs the real nova-nix on example/, and switches with a copy of this PC's Scoop. The first run downloads nixpkgs.
e2e:
    cargo test --package win-rebuild --test e2e --test e2e_packages --test e2e_system --test switch -- --ignored

# Reads this PC's packages and settings and prints what differs; changes nothing.
smoke:
    cargo test -p nix-win-packages --test smoke -- --ignored --nocapture
    cargo test --package nix-win-system -- --ignored --nocapture
