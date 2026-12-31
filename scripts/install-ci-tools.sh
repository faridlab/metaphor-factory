#!/usr/bin/env bash
set -euo pipefail

bin_dir="$RUNNER_TEMP/factory-ci/bin"
mkdir -p "$bin_dir"

install_release() {
    local repo="$1" release="$2" asset="$3" sha256="$4" executable="$5"
    local staging
    staging="$(mktemp -d "$RUNNER_TEMP/factory-tool.XXXXXX")"
    curl --silent --show-error --fail --location --retry 3 \
        "https://github.com/$repo/releases/download/$release/$asset" \
        --output "$staging/$asset"
    printf '%s  %s\n' "$sha256" "$staging/$asset" | shasum -a 256 -c -
    tar -xzf "$staging/$asset" -C "$staging"
    local source
    source="$(find "$staging" -type f -name "$executable")"
    test -f "$source"
    install -m 0755 "$source" "$bin_dir/$executable"
}

case "$(uname -s):$(uname -m)" in
    Darwin:arm64)
        install_release faridlab/dit v0.23.0 dit-aarch64-apple-darwin.tar.gz \
            b6c0e5fa1ee8466cd8eee5a2e5eefe0c80b3783576f1588cc1c3b21955b4e328 dit
        install_release faridlab/metaphor-cli v0.18.0 metaphor-aarch64-apple-darwin.tar.gz \
            682c3682eee73d2b23c3d4032b83666624c8b1e4fdf849ae06a08e0ee41a2bf7 metaphor
        install_release EmbarkStudios/cargo-deny 0.20.2 cargo-deny-0.20.2-aarch64-apple-darwin.tar.gz \
            fe67d82a10d8597a3549364cb733a3f9cc1bfff9031b7ae46384a9f2a72090c3 cargo-deny
        ;;
    Linux:x86_64)
        install_release faridlab/dit v0.23.0 dit-x86_64-unknown-linux-gnu.tar.gz \
            684a40129eca4b173c6e31618711b1ea82237d20dd7600baac9e58ebd9c5cf49 dit
        install_release EmbarkStudios/cargo-deny 0.20.2 cargo-deny-0.20.2-x86_64-unknown-linux-musl.tar.gz \
            9f12ed4c49936e09b48bf862b595cde2fe64fcbd9d74dfacac6131ca824c8d5f cargo-deny
        # The v0.18.0 release publishes macOS binaries only.
        cargo install --git https://github.com/faridlab/metaphor-cli.git \
            --rev b7e5acd88b50ee97ec3e79da55166531a95cc71b \
            --locked --debug --root "$RUNNER_TEMP/factory-ci" metaphor-cli
        ;;
    *)
        printf 'No pinned CI tools for %s:%s\n' "$(uname -s)" "$(uname -m)" >&2
        exit 1
        ;;
esac

"$bin_dir/dit" --version
"$bin_dir/metaphor" --version
"$bin_dir/cargo-deny" --version
printf '%s\n' "$bin_dir" >> "$GITHUB_PATH"
