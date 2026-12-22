default:
    @vx just --list

check:
    cargo fmt --all -- --check
    cargo test --locked
    cargo clippy --locked --all-targets -- -D warnings
