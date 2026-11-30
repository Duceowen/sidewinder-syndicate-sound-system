#!/bin/sh
# Copyright (C) 2026 Keel contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Build a release tarball. Run from anywhere.
set -eu
cd "$(dirname "$0")/../.."
cargo build --release -p keel-app
stage=dist/keel
rm -rf "$stage"
mkdir -p "$stage"
cp target/release/keel "$stage/keel"
cp packaging/keel.desktop "$stage/keel.desktop"
cp README.md "$stage/README.md"
cp docs/CONTENT_GUIDELINES.md "$stage/CONTENT_GUIDELINES.md"
tar -C dist -czf dist/keel-linux-x86_64.tar.gz keel
echo "wrote dist/keel-linux-x86_64.tar.gz"
