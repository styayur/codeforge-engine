#!/usr/bin/env bash
# Installs the published Linux desktop packages on a clean Ubuntu runner under Xvfb and
# records DEB install, upgrade, launch and removal plus AppImage launch. Provenance is
# required on Ergondesu releases. Historical upgrade fixtures use frozen checksums.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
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
  python3 "$repo/scripts/checksum_release_assets.py" verify-installers "$dir" "$tag" linux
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
test_picker_closed() { ! xdotool search --onlyvisible --name '^Open repository$' >/dev/null 2>&1; }
app_alive() { kill -0 "$app_pid" 2>/dev/null; }

launch() {
  local label=$1; shift
  env -u GH_TOKEN "$@" > "$out/app-$label.log" 2>&1 &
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
  if [[ "$label" == deb-to || "$label" == deb-open ]]; then
    local win width picker
    win=$(xdotool search --onlyvisible --name "^${title}\$" | head -1)
    width=$(xdotool getwindowgeometry --shell "$win" | awk -F= '/^WIDTH=/ {print $2}')
    xdotool windowfocus "$win" mousemove --window "$win" "$((width - 95))" 28 click 1
    wait_for 20 xdotool search --onlyvisible --name '^Open repository$'
    picker=$(xdotool search --onlyvisible --name '^Open repository$' | head -1)
    if [ "$label" = deb-to ]; then
      import -display "$DISPLAY" -window root "$out/repository-picker.png"
      xdotool windowfocus "$picker" key Escape
      wait_for 15 test_picker_closed
      app_alive && window_present || exit 1
      step '{step:"interaction",action:"open native repository picker and cancel"}'
      if [ "$title" = Ergondesu ]; then
        # Dialog teardown precedes the asynchronous WebView state change.
        # Require the same installed process to accept a second click.
        xdotool windowfocus "$win" mousemove --window "$win" 100 120
        sleep 4
        xdotool mousemove --window "$win" "$((width - 95))" 28
        sleep 0.5
        xdotool click 1
        if ! wait_for 20 xdotool search --onlyvisible --name '^Open repository$'; then
          import -display "$DISPLAY" -window root "$out/reopen-failure.png"
          exit 1
        fi
        picker=$(xdotool search --onlyvisible --name '^Open repository$' | head -1)
        import -display "$DISPLAY" -window root "$out/reopened-picker.png"
        xdotool windowfocus "$picker" key Escape
        wait_for 15 test_picker_closed
        app_alive && window_present || exit 1
        step '{step:"interaction",action:"reopened picker after cancellation in same process"}'
      fi
    else
      sleep 2
      import -display "$DISPLAY" -window "$picker" "$out/bookmarks.png"
      # Locate our named GTK bookmark in the sidebar, then explicitly click
      # Open. Return alone can navigate to a folder without choosing it.
      local row pw ph
      convert "$out/bookmarks.png" -crop 150x700+0+0 +repage -resize 300% "$work/places.png"
      for mode in 11 6; do
        tesseract "$work/places.png" "$out/places-$mode" -l eng --psm "$mode" tsv
        row=$(awk -F '\t' 'tolower($12) ~ /genesis/ {print int(($8 + $10 / 2) / 3)}' "$out/places-$mode.tsv")
        if [[ "$row" =~ ^[0-9]+$ ]]; then break; fi
      done
      [[ "$row" =~ ^[0-9]+$ ]] || { echo "Genesis bookmark not found" >&2; exit 1; }
      xdotool windowfocus "$picker" mousemove --window "$picker" 59 "$row" click 1
      sleep 2
      import -display "$DISPLAY" -window "$picker" "$out/selected-folder.png"
      read -r pw ph < <(identify -format '%w %h\n' "$out/selected-folder.png")
      xdotool mousemove --window "$picker" "$((pw - 48))" "$((ph - 24))" click 1
      if ! wait_for 15 test_picker_closed; then
        import -display "$DISPLAY" -window root "$out/selection-failure.png"
        exit 1
      fi
      sleep 8
      app_alive && window_present || exit 1
      import -display "$DISPLAY" -window "$win" "$out/workspace.png"
      convert "$out/workspace.png" -resize 200% "$work/zoom.png"
      for mode in 11 6; do
        tesseract "$work/zoom.png" "$out/workspace-$mode" -l eng --psm "$mode"
      done
      grep -Eiq 'Genesis[[:space:]]*Sample' "$out/workspace-11.txt" "$out/workspace-6.txt"
      grep -Fiq 'Languages' "$out/workspace-11.txt" "$out/workspace-6.txt"
      find "$fixture" -type f -exec sha256sum {} + | sort > "$work/files-after"
      cmp "$work/files-before" "$work/files-after"
      step '{step:"interaction",action:"opened GenesisSample",languages_rendered:true,files_unchanged:true}'
    fi
  fi
  kill "$app_pid"
  wait "$app_pid" 2>/dev/null || true
  app_pid=
}

package_binary() { dpkg -L "$1" | grep -E '^/usr/bin/' | head -n1; }

[[ "$from_tag" =~ ^v[0-9][0-9A-Za-z.-]+$ && "$to_tag" =~ ^v[0-9][0-9A-Za-z.-]+$ ]]
[[ "$from_tag" != "$to_tag" ]] || { echo "upgrade requires distinct tags" >&2; exit 1; }
download "$from_tag"
if [[ ${4:-} == --readback ]]; then
  [[ $# == 5 && $to_tag == "$RELEASE_TAG" && $to_tag == v2.0.0 ]] || exit 1
  # The release job already normalized the DEB. Never repack the read-back.
  env -u GH_TOKEN python3 "$repo/scripts/verify_release_native.py" "$5"
  mkdir "$work/$to_tag"
  for ext in deb AppImage; do
    name="ergondesu_${to_tag#v}_amd64.$ext"
    cp "$5/$name" "$work/$to_tag/$name"
    cmp "$5/$name" "$work/$to_tag/$name"
    sha=$(sha256sum "$work/$to_tag/$name" | cut -d' ' -f1)
    step --arg tag "$to_tag" --arg name "$name" --arg sha "$sha" \
      '{step:"release_readback",tag:$tag,asset:$name,sha256:$sha,checksum_matches_release:true}'
  done
elif [ -n "${4:-}" ]; then
  mkdir -p "$work/$to_tag"
  for ext in deb AppImage; do
    files=("$4/${ext,,}/"*_amd64."$ext")
    [ "${#files[@]}" = 1 ] && [ -f "${files[0]}" ] || exit 1
    name=$(basename "${files[0]}")
    name=${name// /.}
    [[ "$name" == *"_${to_tag#v}_amd64.$ext" ]] || { echo "unexpected bundle version" >&2; exit 1; }
    if [[ "$ext" == deb && "$to_tag" == v2.0.0 ]]; then
      PYTHONPATH="$repo" python3 - "${files[0]}" "$work/$to_tag/$name" <<'PY'
from pathlib import Path
import sys
from scripts.package_release_assets import package_genesis_deb
package_genesis_deb(Path(sys.argv[1]), Path(sys.argv[2]), "2.0.0")
PY
    else
      cp "${files[0]}" "$work/$to_tag/$name"
    fi
    source_sha=$(sha256sum "${files[0]}" | cut -d' ' -f1)
    installed_sha=$(sha256sum "$work/$to_tag/$name" | cut -d' ' -f1)
    [[ "$source_sha" =~ ^[0-9a-f]{64}$ && "$installed_sha" =~ ^[0-9a-f]{64}$ ]] || exit 1
    if [[ "$ext" != deb || "$to_tag" != v2.0.0 ]]; then
      [[ "$source_sha" == "$installed_sha" ]] || exit 1
    fi
    step --arg name "$name" --arg source_sha "$source_sha" --arg sha "$installed_sha" \
      '{step:"internal_build",asset:$name,source_sha256:$source_sha,sha256:$sha}'
  done
else
  download "$to_tag"
fi
unset GH_TOKEN

# Use a private GTK bookmark on the clean CI runner. Keep the same config
# directory throughout install, upgrade, interaction and launch.
export XDG_CONFIG_HOME="$work/config"
mkdir -p "$XDG_CONFIG_HOME/gtk-3.0"
fixture="$work/GenesisSample"
mkdir -p "$fixture/src"
printf '[package]\nname = "genesis-sample"\nversion = "0.1.0"\nedition = "2021"\n' > "$fixture/Cargo.toml"
printf 'pub fn hello() {}\n' > "$fixture/src/lib.rs"
find "$fixture" -type f -exec sha256sum {} + | sort > "$work/files-before"
python3 - "$fixture" > "$XDG_CONFIG_HOME/gtk-3.0/bookmarks" <<'PY'
from pathlib import Path
import sys
print(Path(sys.argv[1]).resolve().as_uri(), "Genesis")
PY

export DISPLAY=:99
Xvfb "$DISPLAY" -screen 0 1600x1000x24 >/dev/null 2>&1 &
xvfb_pid=$!
wait_for 20 xdpyinfo -display "$DISPLAY" >/dev/null

old_deb=$(ls "$work/$from_tag"/*_amd64.deb)
new_deb=$(ls "$work/$to_tag"/*_amd64.deb)
package=$(dpkg-deb -f "$new_deb" Package)

expected_deb_version() {
  if [[ "$1" == v2.0.0 ]]; then echo '2.0.0+genesis.1'; else echo "${1#v}"; fi
}
test "$(dpkg-deb -f "$old_deb" Version)" = "$(expected_deb_version "$from_tag")"
test "$(dpkg-deb -f "$new_deb" Version)" = "$(expected_deb_version "$to_tag")"
test "$package" = "$(dpkg-deb -f "$old_deb" Package)"
dpkg --compare-versions "$(dpkg-deb -f "$new_deb" Version)" gt "$(dpkg-deb -f "$old_deb" Version)"
sudo apt-get install -y "$old_deb"
test "$(dpkg-query -W -f='${Version}' "$package")" = "$(dpkg-deb -f "$old_deb" Version)"
step --arg pkg "$package" --arg version "$(dpkg-query -W -f='${Version}' "$package")" --arg bin "$(package_binary "$package")" \
  '{step:"deb_install", package:$pkg, installed_version:$version, binary:$bin}'
if [[ "$(basename "$old_deb")" == ergondesu_* ]]; then title=Ergondesu; fi
launch deb-from "$(package_binary "$package")"
data_dir="$HOME/.local/share/$identifier"
mkdir -p "$data_dir"
echo 'kept across upgrade' > "$data_dir/upgrade-sentinel.txt"
sha256sum "$data_dir/upgrade-sentinel.txt" > "$work/sentinel.sha256"

sudo apt-get install -y "$new_deb"
test "$(dpkg-query -W -f='${Version}' "$package")" = "$(dpkg-deb -f "$new_deb" Version)"
sha256sum -c "$work/sentinel.sha256"
step --arg version "$(dpkg-query -W -f='${Version}' "$package")" --argjson kept "$( [ -f "$data_dir/upgrade-sentinel.txt" ] && echo true || echo false )" \
  '{step:"deb_upgrade", installed_version:$version, sentinel_kept:$kept}'
if [[ -n "${4:-}" || "$(basename "$new_deb")" == ergondesu_* ]]; then title=Ergondesu; fi
launch deb-to "$(package_binary "$package")"
# The native dialog can disappear before the WebView processes cancellation
# and enables the button again. Exercise selection on a fresh installed launch.
if [ "$title" = Ergondesu ]; then
  launch deb-open "$(package_binary "$package")"
fi
bin=$(package_binary "$package")

sudo apt-get remove -y "$package"
sha256sum -c "$work/sentinel.sha256"
step --argjson gone "$( [ -e "$bin" ] && echo false || echo true )" \
  --arg status "$(dpkg-query -W -f='${db:Status-Abbrev}' "$package" 2>/dev/null || echo absent)" \
  --argjson data "$( [ -d "$data_dir" ] && echo true || echo false )" \
  '{step:"deb_remove", binary_removed:$gone, dpkg_status:$status, user_data_dir_remaining:$data}'
[ ! -e "$bin" ] || { echo "binary $bin still present after removal" >&2; exit 1; }

appimage=$(ls "$work/$to_tag"/*_amd64.AppImage)
chmod +x "$appimage"
launch appimage-to "$appimage"
