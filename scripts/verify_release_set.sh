#!/usr/bin/env bash
# Verify an independent download against the original workflow artifact.
set -euo pipefail
test "$#" = 2 || test "$#" = 3
expected=$1
download=$2
stage=${3:-draft}
test "$(realpath "$expected")" != "$(realpath "$download")"
cmp "$expected/checksums.txt" "$download/checksums.txt"
test "$GITHUB_REPOSITORY" = styayur/Ergondesu
test "$GITHUB_REPOSITORY_ID" = 1400085574
python3 scripts/verify_release_download.py "$download" --stage "$stage" \
  --commit "$GITHUB_SHA" --tag "$RELEASE_TAG" --run "$GITHUB_RUN_ID" --attempt "$GITHUB_RUN_ATTEMPT" \
  --checksum-sha256 "$(sha256sum "$expected/checksums.txt" | cut -d' ' -f1)"
