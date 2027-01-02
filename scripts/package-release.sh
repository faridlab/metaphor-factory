#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    printf 'Usage: %s OUTPUT_DIRECTORY\n' "$0" >&2
    exit 2
fi

output=$(python3 -c 'import pathlib, sys; print(pathlib.Path(sys.argv[1]).resolve())' "$1")
if [[ -e "$output" || -L "$output" ]]; then
    printf 'Output directory already exists: %s\n' "$output" >&2
    exit 2
fi

source_root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$source_root"
if [[ -n "$(git status --porcelain)" ]]; then
    printf 'Package from a clean Git checkout.\n' >&2
    exit 2
fi

revision=$(git rev-parse HEAD)
version=$(cargo metadata --locked --format-version 1 --no-deps |
    python3 -c 'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "metaphor-factory"))')
target=$(rustc -vV | sed -n 's/^host: //p')
if [[ -z "$target" ]]; then
    printf 'Could not determine the native Rust target.\n' >&2
    exit 2
fi

scratch=$(mktemp -d "${TMPDIR:-/tmp}/metaphor-factory-package.XXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
archive="metaphor-factory-$version.crate"
bundle="metaphor-factory-$version-$target"
mkdir -p "$scratch/dist" "$scratch/unpacked" "$scratch/bundle/$bundle/bin" "$scratch/bundle/$bundle/docs"

cargo package --locked --no-verify --target-dir "$scratch/target"
cp "$scratch/target/package/$archive" "$scratch/dist/"
tar -xzf "$scratch/dist/$archive" -C "$scratch/unpacked"
package="$scratch/unpacked/metaphor-factory-$version"
python3 - "$package/.cargo_vcs_info.json" "$revision" <<'PY'
import json
from pathlib import Path
import sys

archive_revision = json.loads(Path(sys.argv[1]).read_text())["git"]["sha1"]
if archive_revision != sys.argv[2]:
    raise SystemExit("Source archive revision differs from checkout")
PY

cargo install --locked --path "$package" --root "$scratch/install" --target "$target" --target-dir "$scratch/target"
test "$("$scratch/install/bin/metaphor-factory" --version)" = "metaphor-factory $version"
cp "$scratch/install/bin/metaphor-factory" "$scratch/bundle/$bundle/bin/"
if [[ $(uname -s) == Darwin ]]; then
    bash "$package/scripts/build-presence-helper.sh" "$scratch/bundle/$bundle/bin/metaphor-factory-presence"
fi
cp "$package/docs/approval-presence.md" "$scratch/bundle/$bundle/docs/"
cp "$package/README.md" "$scratch/bundle/$bundle/"
cp "$package/docs/install.md" "$package/docs/recovery.md" "$package/docs/shared-pilot.md" "$scratch/bundle/$bundle/docs/"
printf '%s\n' "$revision" > "$scratch/bundle/$bundle/SOURCE-REVISION"
COPYFILE_DISABLE=1 tar -czf "$scratch/dist/$bundle.tar.gz" -C "$scratch/bundle" "$bundle"
(
    cd "$scratch/dist"
    shasum -a 256 "$bundle.tar.gz" "$archive" > SHA256SUMS
    shasum -a 256 -c SHA256SUMS
)

mkdir -p "$(dirname -- "$output")"
mkdir -- "$output"
cp "$scratch/dist/$bundle.tar.gz" "$scratch/dist/$archive" "$scratch/dist/SHA256SUMS" "$output/"
printf 'Packaged %s from %s in %s\n' "$version" "$revision" "$output"
