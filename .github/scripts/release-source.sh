#!/usr/bin/env bash
# Homebrew and AUR use GitHub's tag archive, NOT cargo-dist's source.tar.gz.
# Check the archive once, before publishing anything, and share its digest.
set -euo pipefail

tag=${1:?expected a stable release tag}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'Expected vX.Y.Z' >&2; exit 1; }
url="https://github.com/HaseebKhalid1507/SynapsCLI/archive/refs/tags/$tag.tar.gz"
dir=$(mktemp -d)
trap 'rm -rf -- "$dir"' EXIT
curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
    --retry 4 --connect-timeout 15 --max-time 120 --output "$dir/source.tar.gz" "$url"
# A 200 response may still be an error page, a partial file or a stale tag.
# Decompress to a file: get-tar-commit-id reads only the first 1024 bytes.
gzip -dc "$dir/source.tar.gz" > "$dir/source.tar"
commit=$(git get-tar-commit-id < "$dir/source.tar")
[[ $commit == "$(git rev-parse HEAD)" ]] || { echo "Wrong source commit: $commit" >&2; exit 1; }
tar -xOf "$dir/source.tar" "SynapsCLI-${tag#v}/Cargo.toml" | cmp - Cargo.toml
sha256sum "$dir/source.tar.gz" | cut -d' ' -f1
