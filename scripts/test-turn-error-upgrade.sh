#!/usr/bin/env bash
# Build the last reader before turn errors with only the test harness added.
# Both processes use the same temporary database, transcript and inode.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
unset HERDR_SESSION HERDR_SOCKET_PATH HERDR_CLIENT_SOCKET_PATH HERDR_PANE_ID HERDR_ENV
lab=$(mktemp -d)
trap 'rm -rf "$lab"' EXIT
export HERDR_UPGRADE_LAB=$lab
mkdir "$lab/old"
git archive 79c82fbebe10aceb0810f0727aa00f4db35dcc62 | tar -x -C "$lab/old"
# The build script links the library inside this extraction by absolute path.
touch "$lab/old/build.rs"
dir=src/app/transcripts/durable
cp "$dir/turn_error_upgrade.rs" "$lab/old/$dir/"
printf '\n#[path = "turn_error_upgrade.rs"]\nmod turn_error_upgrade;\n' >> "$lab/old/$dir/tests.rs"
export HERDR_CONFLICT_TEST_HOME="$lab/home"
mkdir -p "$HERDR_CONFLICT_TEST_HOME/.claude/sessions"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export ZIG_GLOBAL_CACHE_DIR="${ZIG_GLOBAL_CACHE_DIR:-$HOME/.cache/zig}"
export HOME="$HERDR_CONFLICT_TEST_HOME"
# Run the whole module, including upgrades with a pending agy background Stop or tool result.
args=(turn_error_upgrade:: -- --ignored)
CARGO_TARGET_DIR="$PWD/target/turn-error-old" HERDR_UPGRADE_WRITE=1 cargo test --locked --bin herdr --manifest-path "$lab/old/Cargo.toml" "${args[@]}"
cargo test --locked --bin herdr "${args[@]}"
