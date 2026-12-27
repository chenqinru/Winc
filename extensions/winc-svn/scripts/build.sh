#!/usr/bin/env bash
set -euo pipefail

target="${1:?a Rust target triple is required}"
destination="${2:?the bundled plugin directory is required}"
project="$(cd "$(dirname "$0")/.." && pwd)"
build_dir="$project/target"
cargo build --locked --release --manifest-path "$project/Cargo.toml" --target-dir "$build_dir" --target "$target"

install -d "$destination/locales" "$destination/icons"
install -m755 "$build_dir/$target/release/winc-svn" "$destination/winc-svn"
install -m644 "$project/plugin.json" "$destination/plugin.json"
install -m644 "$project/locales/"*.json "$destination/locales/"
install -m644 "$project/icons/"*.svg "$destination/icons/"
