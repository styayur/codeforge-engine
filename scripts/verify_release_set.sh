#!/usr/bin/env bash
# Verify an independent download against the original workflow artifact.
set -euo pipefail
test "$#" = 2
expected=$1
download=$2
test "$(realpath "$expected")" != "$(realpath "$download")"
cmp "$expected/checksums.txt" "$download/checksums.txt"
python3 scripts/checksum_release_assets.py verify "$expected/checksums.txt" "$download"
python3 scripts/checksum_release_assets.py validate-payloads "$download" "$RELEASE_TAG" --complete
test "$GITHUB_REPOSITORY" = styayur/Ergondesu
test "$GITHUB_REPOSITORY_ID" = 1400085574
jq -se --arg repo "$GITHUB_REPOSITORY" --arg id "$GITHUB_REPOSITORY_ID" \
  --arg run "$GITHUB_RUN_ID" --arg attempt "$GITHUB_RUN_ATTEMPT" --arg sha "$GITHUB_SHA" --arg tag "$RELEASE_TAG" \
  'length == 1 and (.[0] | type == "object" and .repository == $repo and .repository_id == $id and .tag == $tag and .commit == $sha and .run == $run and .attempt == $attempt)' "$download/source.json"
for file in "$download"/*; do
  gh attestation verify "$file" --repo "$GITHUB_REPOSITORY" \
    --source-digest "$GITHUB_SHA" --source-ref "refs/tags/$RELEASE_TAG" \
    --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release.yml" \
    --predicate-type https://slsa.dev/provenance/v1
done
