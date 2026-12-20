#!/usr/bin/env bash
# Verify an independent download against the original workflow artifact.
set -euo pipefail
test "$#" = 2
expected=$1
download=$2
test "$(realpath "$expected")" != "$(realpath "$download")"
cmp "$expected/checksums.txt" "$download/checksums.txt"
python3 scripts/checksum_release_assets.py verify "$expected/checksums.txt" "$download"
for file in "$download"/*; do
  gh attestation verify "$file" --repo "$GITHUB_REPOSITORY" \
    --source-digest "$GITHUB_SHA" --source-ref "refs/tags/$RELEASE_TAG" \
    --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release.yml" \
    --predicate-type https://slsa.dev/provenance/v1
done
