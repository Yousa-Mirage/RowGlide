#!/usr/bin/env bash
# libduckdb-sys 1.20000.1 cannot publish an unpacked tree over a partial cache.
# Keep complete trees and compiled objects; the build script restores missing trees.
set -euo pipefail
for tree in "${1:?expected a Cargo target directory}"/duckdb-sources/*; do
    if [[ -d "$tree" && "${tree##*/}" =~ ^[0-9a-f]{16}$ && ! -f "$tree/.complete" ]]; then
        echo "Removing incomplete bundled DuckDB sources: $tree"
        rm -rf -- "$tree"
    fi
done
