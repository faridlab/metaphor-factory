#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    printf 'Usage: %s OUTPUT\n' "$0" >&2
    exit 2
fi
if [[ $(uname -s) != Darwin ]]; then
    printf 'The Touch ID presence helper requires macOS.\n' >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
swiftc -O "$root/helpers/presence/main.swift" -o "$1"
