#!/usr/bin/env bash
# Installs the published Linux desktop packages on a clean Ubuntu runner under Xvfb and
# records DEB install, upgrade, launch and removal plus AppImage launch. Provenance is
# queried and recorded, never asserted; a SHA-256 match is integrity, not a signature.
set -euo pipefail

from_tag=$1
to_tag=$2
out=$(realpath -m "$3")
work="${RUNNER_TEMP:-/tmp}/desktop-install"
title='CodeForge Engine'
identifier='dev.codeforge.engine'
mkdir -p "$work" "$out"
steps="$out/linux-steps.jsonl"
: > "$steps"

step() { jq -cn "$@" | tee -a "$steps"; }

finish() {
  local status=$?
  local outcome=pass
  [ "$status" -eq 0 ] || outcome=fail
  [ -n "${app_pid:-}" ] && kill "$app_pid" 2>/dev/null || true
  [ -n "${xvfb_pid:-}" ] && kill "$xvfb_pid" 2>/dev/null || true
  jq -n --arg from "$from_tag" --arg to "$to_tag" --arg outcome "$outcome" \
    --arg os "$(. /etc/os-release && echo "$PRETTY_NAME")" --arg kernel "$(uname -r)" \
    --slurpfile steps "$steps" \
    '{kind:"desktop_install_linux", runner:{os:$os, kernel:$kernel}, from_tag:$from, to_tag:$to, steps:$steps, outcome:$outcome}' \
    > "$out/linux.json"
}
trap finish EXIT

download() {
  local tag=$1 dir="$work/$1"
  gh release download "$tag" --repo "$GITHUB_REPOSITORY" --dir "$dir" --clobber \
    --pattern '*_amd64.deb' --pattern '*_amd64.AppImage' --pattern 'checksums.txt'
  for asset in "$dir"/*_amd64.deb "$dir"/*_amd64.AppImage; do
    local name expected actual
    name=$(basename "$asset")
    expected=$(awk -v n="$name" '$2 == n || $2 == "*" n {print $1}' "$dir/checksums.txt")
    actual=$(sha256sum "$asset" | cut -d' ' -f1)
    [ -n "$expected" ] || { echo "$name missing from $tag checksums.txt" >&2; exit 1; }
    [ "$actual" = "$expected" ] || { echo "$name SHA-256 $actual != published $expected" >&2; exit 1; }
    step --arg tag "$tag" --arg asset "$name" --arg sha "$actual" \
      '{step:"download", tag:$tag, asset:$asset, sha256:$sha, checksum_matches_release:true}'
  done
}

wait_for() {
  local seconds=$1; shift
  local deadline=$((SECONDS + seconds))
  until "$@"; do
    [ "$SECONDS" -lt "$deadline" ] || return 1
    sleep 0.5
  done
}

window_present() { xdotool search --name "^${title}\$" >/dev/null 2>&1; }
app_alive() { kill -0 "$app_pid" 2>/dev/null; }

launch() {
  local label=$1; shift
  "$@" > "$out/app-$label.log" 2>&1 &
  app_pid=$!
  if ! wait_for 90 window_present; then
    echo "no '$title' window for $label (alive: $(app_alive && echo yes || echo no))" >&2
    exit 1
  fi
  # Let the WebView paint before judging the frame.
  sleep 8
  app_alive || { echo "$label exited after mapping its window" >&2; exit 1; }
  import -display "$DISPLAY" -window root "$out/launch-$label.png"
  local colors
  colors=$(identify -format '%k' "$out/launch-$label.png")
  [ "$colors" -gt 64 ] || { echo "$label frame looks blank ($colors colours)" >&2; exit 1; }
  step --arg label "$label" --argjson colors "$colors" --argjson data "$( [ -d "$HOME/.local/share/$identifier" ] && echo true || echo false )" \
    '{step:"launch", label:$label, window_mapped:true, alive_after_8s:true, screenshot_unique_colours:$colors, webview_data_dir_exists:$data}'
  kill "$app_pid"
  wait "$app_pid" 2>/dev/null || true
  app_pid=
}

package_binary() { dpkg -L "$1" | grep -E '^/usr/bin/' | head -n1; }

download "$from_tag"
download "$to_tag"

export DISPLAY=:99
Xvfb "$DISPLAY" -screen 0 1600x1000x24 >/dev/null 2>&1 &
xvfb_pid=$!
wait_for 20 xdpyinfo -display "$DISPLAY" >/dev/null

old_deb=$(ls "$work/$from_tag"/*_amd64.deb)
new_deb=$(ls "$work/$to_tag"/*_amd64.deb)
package=$(dpkg-deb -f "$new_deb" Package)

sudo apt-get install -y "$old_deb"
step --arg pkg "$package" --arg version "$(dpkg-query -W -f='${Version}' "$package")" --arg bin "$(package_binary "$package")" \
  '{step:"deb_install", package:$pkg, installed_version:$version, binary:$bin}'
launch deb-from "$(package_binary "$package")"
data_dir="$HOME/.local/share/$identifier"
mkdir -p "$data_dir"
echo 'kept across upgrade' > "$data_dir/upgrade-sentinel.txt"

sudo apt-get install -y "$new_deb"
step --arg version "$(dpkg-query -W -f='${Version}' "$package")" --argjson kept "$( [ -f "$data_dir/upgrade-sentinel.txt" ] && echo true || echo false )" \
  '{step:"deb_upgrade", installed_version:$version, sentinel_kept:$kept}'
launch deb-to "$(package_binary "$package")"
bin=$(package_binary "$package")

sudo apt-get remove -y "$package"
step --argjson gone "$( [ -e "$bin" ] && echo false || echo true )" \
  --arg status "$(dpkg-query -W -f='${db:Status-Abbrev}' "$package" 2>/dev/null || echo absent)" \
  --argjson data "$( [ -d "$data_dir" ] && echo true || echo false )" \
  '{step:"deb_remove", binary_removed:$gone, dpkg_status:$status, user_data_dir_remaining:$data}'
[ ! -e "$bin" ] || { echo "binary $bin still present after removal" >&2; exit 1; }

appimage=$(ls "$work/$to_tag"/*_amd64.AppImage)
chmod +x "$appimage"
launch appimage-to "$appimage"

for asset in "$new_deb" "$appimage"; do
  set +e
  result=$(gh attestation verify "$asset" --repo "$GITHUB_REPOSITORY" 2>&1)
  code=$?
  set -e
  step --arg asset "$(basename "$asset")" --argjson code "$code" --arg first "$(printf '%s\n' "$result" | grep -v '^\s*$' | head -n1)" \
    '{step:"provenance_query", asset:$asset, gh_attestation_verify_exit:$code, first_line:$first}'
done
