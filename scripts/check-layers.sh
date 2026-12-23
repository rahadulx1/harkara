#!/bin/sh
# Only harkara-app may depend on GPUI, so everything else also works without a window.
set -eu
cd "$(dirname "$0")/.."
bad=$(grep -lE '^[[:space:]]*"?gpui' crates/*/Cargo.toml | grep -v '^crates/harkara-app/' || true)
if [ -n "$bad" ]; then
    echo "these crates must not depend on GPUI: $bad" >&2
    exit 1
fi
