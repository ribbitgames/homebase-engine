#!/bin/sh
# Checks everything here: `sh check.sh`, before each push to main.
set -eu
cd "$(dirname "$0")"

cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
# What a game in a browser is made of. The rest is for windows and servers.
cargo clippy --locked -p homebase_engine --target wasm32-unknown-unknown -- -D warnings
cargo test --locked --workspace
echo "All passed on $(git rev-parse --short HEAD)"
