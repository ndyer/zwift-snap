#!/usr/bin/env bash
# Exercise the Rust GTK preview with Mir and yarf, without running Wine.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
runtime="${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR must be set}"
socket="wayland-$$"
stage="$(mktemp -d "${HOME}/zwift-gtk-preview.XXXXXX")"
mir_pid=""
gui_pid=""
socket_linked=false

cleanup() {
    if [[ -n ${gui_pid} ]]; then kill "${gui_pid}" 2>/dev/null || true; wait "${gui_pid}" 2>/dev/null || true; fi
    if [[ -n ${mir_pid} ]]; then kill "${mir_pid}" 2>/dev/null || true; wait "${mir_pid}" 2>/dev/null || true; fi
    if [[ ${socket_linked} == true ]]; then rm -f "${runtime}/snap.yarf/${socket}"; fi
    echo "GTK preview artifacts: ${stage}"
}
trap cleanup EXIT

cargo build --manifest-path "${root}/zwsnap-gui/Cargo.toml" --features gtk-ui
mkdir -p "${stage}/suite" "${stage}/close-suite" "${stage}/settings-suite" "${stage}/runtime-suite" "${stage}/accounts-suite" "${stage}/out" "${runtime}/snap.yarf"
cp "${root}/tests/gtk-preview/preview.robot" "${root}/tests/tools/yarf/yarf_ocr.py" "${root}/tests/tools/yarf/yarf_frames.py" "${stage}/suite/"
cp "${root}/tests/gtk-preview/close.robot" "${root}/tests/tools/yarf/yarf_ocr.py" "${root}/tests/tools/yarf/yarf_frames.py" "${stage}/close-suite/"
cp "${root}/tests/gtk-preview/settings.robot" "${root}/tests/tools/yarf/yarf_ocr.py" "${root}/tests/tools/yarf/yarf_frames.py" "${stage}/settings-suite/"
cp "${root}/tests/gtk-preview/runtime.robot" "${root}/tests/tools/yarf/yarf_ocr.py" "${root}/tests/tools/yarf/yarf_frames.py" "${stage}/runtime-suite/"
cp "${root}/tests/gtk-preview/accounts.robot" "${root}/tests/tools/yarf/yarf_ocr.py" "${root}/tests/tools/yarf/yarf_frames.py" "${stage}/accounts-suite/"
cp "${root}/tests/tools/yarf/input.py" "${stage}/"

# every frame the suites capture is kept here, so a failed wait can be replayed with
# 'tests/tools/yarf/yarf.sh ocr <frames> -g <text>'
mkdir -p "${stage}/frames"
export YARF_FRAME_DIR="${stage}/frames"

export WAYLAND_DISPLAY="${socket}" XDG_SESSION_TYPE=wayland
if [[ -e ${runtime}/${socket} || -L ${runtime}/${socket} || -e ${runtime}/${socket}.lock \
    || -e ${runtime}/snap.yarf/${socket} || -L ${runtime}/snap.yarf/${socket} ]]; then
    echo "Wayland socket name already in use: ${socket}" >&2
    exit 1
fi
mir-test-tools.demo-server \
    --add-wayland-extensions zwlr_screencopy_manager_v1:zwlr_virtual_pointer_manager_v1 \
    --platform-display-libs mir:virtual --virtual-output 1280x1024 \
    > >(tee "${stage}/mir.log") 2>&1 &
mir_pid=$!
for ((i = 0; i < 60; i++)); do
    [[ -S ${runtime}/${socket} ]] && break
    kill -0 "${mir_pid}" 2>/dev/null || { echo "Mir exited during startup" >&2; exit 1; }
    sleep 1
done
[[ -S ${runtime}/${socket} ]] || { echo "Mir socket did not appear" >&2; exit 1; }
ln -s "${runtime}/${socket}" "${runtime}/snap.yarf/${socket}"
socket_linked=true

echo "Testing completed progress tile timing"
cargo test --manifest-path "${root}/zwsnap-gui/Cargo.toml" --features gtk-ui \
    gui::tests::completed_tiles_hide_independently_on_the_gtk_main_loop -- --exact --ignored

echo "Testing account card layout"
cargo test --manifest-path "${root}/zwsnap-gui/Cargo.toml" --features gtk-ui \
    gui::accounts_panel::tests::card_bounds_large_avatar_and_wraps_long_name -- --exact --ignored

echo "Testing the bundled icon set resolves"
cargo test --manifest-path "${root}/zwsnap-gui/Cargo.toml" --features gtk-ui \
    gui::icons::tests::all_bundled_icons_resolve -- --exact --ignored
cargo test --manifest-path "${root}/zwsnap-gui/Cargo.toml" --features gtk-ui \
    gui::icons::tests::text_mode_renders_labels -- --exact --ignored

echo "Testing cancellation of a pending decision"
mkdir -p "${stage}/out/close" "${stage}/settings/close"
printf '{"display_mode":"800x600"}' > "${stage}/settings/close/settings.json"
SNAP="${stage}/settings/close" SNAP_USER_COMMON="${stage}/settings/close" \
    "${root}/zwsnap-gui/target/debug/zwsnap-gui" --preview --text-ui \
    > >(tee "${stage}/gui-close.log") 2>&1 &
gui_pid=$!
yarf --platform Mir "${stage}/close-suite" --outdir "${stage}/out/close" \
    2>&1 | tee "${stage}/yarf-close.log"
# shellcheck disable=SC2016
snap run --shell yarf -c \
    'python3 "$1/input.py" "$2" key Alt_L F4' _ "${stage}" "${socket}" 2>&1 | cat
for ((i = 0; i < 50; i++)); do
    kill -0 "${gui_pid}" 2>/dev/null || break
    sleep 0.1
done
if kill -0 "${gui_pid}" 2>/dev/null; then
    echo "GTK preview did not exit after closing the window" >&2
    exit 1
fi
wait "${gui_pid}"
gui_pid=""
grep -q "Launcher cancelled" "${stage}/gui-close.log" \
    || { echo "GTK preview did not report cancellation" >&2; exit 1; }
for mode in fullscreen 800x600; do
    echo "Testing GTK preview in ${mode} mode"
    mkdir -p "${stage}/out/${mode}" "${stage}/settings/${mode}"
    printf '{"display_mode":"%s"}' "${mode}" > "${stage}/settings/${mode}/settings.json"
    SNAP="${stage}/settings/${mode}" SNAP_USER_COMMON="${stage}/settings/${mode}" \
        "${root}/zwsnap-gui/target/debug/zwsnap-gui" --preview --text-ui \
        > >(tee "${stage}/gui-${mode}.log") 2>&1 &
    gui_pid=$!
    yarf --platform Mir "${stage}/suite" --outdir "${stage}/out/${mode}" \
        2>&1 | tee "${stage}/yarf-${mode}.log"
    kill -0 "${gui_pid}" 2>/dev/null || { echo "GTK preview exited unexpectedly" >&2; exit 1; }
    kill "${gui_pid}"
    wait "${gui_pid}" 2>/dev/null || true
    gui_pid=""
done

echo "Testing the Settings dialog opens and closes"
mkdir -p "${stage}/out/settings" "${stage}/settings/settings"
# Fullscreen, like the runtime stage: a windowed launcher is placed at an offset
# by the compositor, so its top-right header controls (including Settings) fall off
# the 1280x1024 output and the suite cannot click them.
printf '{"display_mode":"fullscreen"}' > "${stage}/settings/settings/settings.json"
SNAP="${stage}/settings/settings" SNAP_USER_COMMON="${stage}/settings/settings" \
    "${root}/zwsnap-gui/target/debug/zwsnap-gui" --preview --text-ui \
    > >(tee "${stage}/gui-settings.log") 2>&1 &
gui_pid=$!
yarf --platform Mir "${stage}/settings-suite" --outdir "${stage}/out/settings" \
    2>&1 | tee "${stage}/yarf-settings.log"
# The suite answers the failure decision last, so the launcher must still be up.
kill -0 "${gui_pid}" 2>/dev/null || { echo "GTK preview exited unexpectedly" >&2; exit 1; }
kill "${gui_pid}"
wait "${gui_pid}" 2>/dev/null || true
gui_pid=""

echo "Testing the real GTK lifecycle against stub Wine"
fixture="${stage}/runtime"
game="${fixture}/common/.wine/drive_c/Program Files (x86)/Zwift"
data="${fixture}/common/.wine/drive_c/users/tester/AppData/Local/Zwift"
mkdir -p "${fixture}/bin" "${game}" "${data}" "${stage}/out/runtime"
touch "${game}/ZwiftApp.exe" "${game}/ZwiftLauncher.exe"
# The snap's own ZwiftLauncher.exe (the zwsnap-helpers part), copied into the
# game directory before a launch.
printf 'shim' > "${fixture}/bin/ZwiftLauncher.exe"
# The installed version. `parse_ver_cur` needs a `manifest` attribute even though a
# current install never reads the manifest itself.
printf '<Zwift version="1.0.0" sversion="1.0.0 x" manifest="manifest.xml"/>' \
    > "${game}/Zwift_ver_cur.xml"
# The CDN the launcher syncs against instead of cdn.zwift.com. It serves the same
# version, so the update check finds the install current and transfers nothing.
mkdir -p "${fixture}/cdn"
printf '<Zwift version="1.0.0" sversion="1.0.0 x" manifest="manifest.xml"/>' \
    > "${fixture}/cdn/Zwift_ver_cur.xml"
printf '<ZWIFT><CONFIG/></ZWIFT>' > "${data}/prefs.xml"
# Run the lifecycle fullscreen. A windowed window is placed by the compositor at an
# offset and cannot be made both narrow enough to fit the 1280x1024 output and wide
# enough that the log pane (a fixed 560px split) shows the "... is already installed"
# line unwrapped; fullscreen gives the log pane the full width, like the passing
# preview suite.
printf '{"display_mode":"fullscreen"}' > "${fixture}/common/settings.json"
# Fabricate what the Wine prerequisites leave behind: `installed()` also requires
# them, otherwise the launcher takes the install path instead. Kept in step with the
# sentinels in zwsnap-gui/src/install.rs: the proof is the launcher's own
# `d3dcompiler_47.dll.native` marker, not the DLL (which wineboot seeds anyway), so
# the marker is what keeps the fixture off the install path.
prefix="${fixture}/common/.wine"
mkdir -p "${prefix}/drive_c/windows/system32"
touch "${prefix}/drive_c/windows/system32/d3dcompiler_47.dll"
touch "${prefix}/drive_c/windows/system32/d3dcompiler_47.dll.native"
cat > "${fixture}/bin/winepath" <<'STUB'
#!/bin/sh
printf 'C:\\Zwift\n'
STUB
cat > "${fixture}/bin/wineserver" <<'STUB'
#!/bin/sh
echo "$1" >> "$TEST_ROOT/cleanup"
STUB
cat > "${fixture}/bin/wine" <<'STUB'
#!/bin/sh
set -eu
case "$1" in
start)
    echo 'stub launch output'
    # Record the full command line so the tests can assert the launch token.
    printf '%s\n' "$*" >> "$TEST_ROOT/game-args";;
tasklist)
    case "$5" in
    *ZwiftLauncher.exe) printf 'PID: 41\n';;
    *ZwiftApp.exe)
        if [ ! -f "$TEST_ROOT/release" ]; then
            touch "$TEST_ROOT/game-running"
            printf 'PID: 42\n'
        fi;;
    esac;;
*/wait-for-window.exe) touch "$TEST_ROOT/window-ready";;
taskkill) :;;
*) exit 1;;
esac
STUB
chmod +x "${fixture}/bin/"*
PATH="${fixture}/bin:${PATH}" SNAP="${fixture}" SNAP_USER_COMMON="${fixture}/common" \
    WINEPREFIX="${fixture}/common/.wine" ZWIFT_LOG="${fixture}/common/zwift.log" \
    TEST_ROOT="${fixture}" ZWIFT_NO_GUI=0 ZWIFT_POLL_INTERVAL=1 \
    ZWIFT_CDN_BASE="file://${fixture}/cdn" \
    "${root}/zwsnap-gui/target/debug/zwsnap-gui" --text-ui \
    > >(tee "${stage}/gui-runtime.log") 2>&1 &
gui_pid=$!
yarf --platform Mir "${stage}/runtime-suite" --outdir "${stage}/out/runtime" \
    2>&1 | tee "${stage}/yarf-runtime.log"
[[ ! -f ${fixture}/window-ready && ! -f ${fixture}/game-running ]] \
    || { echo "Real GTK worker launched the game before login" >&2; exit 1; }
kill -0 "${gui_pid}" 2>/dev/null || { echo "Real GTK worker exited while waiting for login" >&2; exit 1; }
# Closing the launcher at the login gate must cancel the worker and clean up Wine.
# shellcheck disable=SC2016
snap run --shell yarf -c \
    'python3 "$1/input.py" "$2" key Alt_L F4' _ "${stage}" "${socket}" 2>&1 | cat
for ((i = 0; i < 100; i++)); do
    kill -0 "${gui_pid}" 2>/dev/null || break
    sleep 0.1
done
if kill -0 "${gui_pid}" 2>/dev/null; then
    echo "Real GTK worker did not exit after cancelling login" >&2
    exit 1
fi
if wait "${gui_pid}"; then
    echo "Cancelled real GTK worker unexpectedly returned success" >&2
    exit 1
fi
gui_pid=""
grep -q 'Launcher cancelled' "${fixture}/common/zwift.log"
# The lifecycle runs fullscreen, so the game is told to go fullscreen rather than to
# a specific resolution.
grep -q '<FULLSCREEN>1</FULLSCREEN>' "${data}/prefs.xml"
[[ $(cat "${fixture}/cleanup") == $'-k\n-w' ]] \
    || { echo "Real GTK worker did not clean up Wine" >&2; exit 1; }

echo "Testing the account picker"
accounts="${stage}/accounts"
mkdir -p "${stage}/out/accounts"
# Reuse the stub Wine fixture above: clicking a rider card must reach the
# same launch path the login gate does.
cp -a "${fixture}" "${accounts}"
rm -f "${accounts}/cleanup" "${accounts}/window-ready" "${accounts}/game-running" \
    "${accounts}/release" "${accounts}/game-args" "${accounts}/common/zwift.log"
# Two remembered accounts, with no stored session: a click cannot launch (there
# is no session to re-authenticate from and no token), so the launcher must ask
# the rider to log in instead. The first is the last used one and keeps imperial
# units, so its card is unmistakable: 2444 m of climbing is 8,018 ft and
# 834 minutes is 13h. It also carries a level (42) with 34% progress, which
# draws the level bar. The second is metric.
mkdir -p "${accounts}/common/accounts/first" "${accounts}/common/accounts/second"
cat > "${accounts}/common/accounts.json" <<'JSON'
{
  "version": 1,
  "last_used": "first",
  "accounts": [
    {
      "id": "first",
      "name": "Offline Tester",
      "first_name": "Offline",
      "last_name": "Tester",
      "use_metric": false,
      "distance_meters": 233400,
      "elevation_meters": 2444,
      "time_minutes": 834,
      "weight_grams": 70000,
      "ftp": 200,
      "level": 42,
      "level_progress": 34
    },
    {
      "id": "second",
      "name": "Second Rider",
      "first_name": "Second",
      "last_name": "Rider",
      "use_metric": true,
      "distance_meters": 1000,
      "elevation_meters": 10,
      "time_minutes": 5
    }
  ]
}
JSON
# A roomy window: the rider cards carry avatars, stat chips and a remove icon,
# so a small window clips them and the OCR assertions fail.
printf '{"display_mode":"1200x900"}' > "${accounts}/common/settings.json"

PATH="${accounts}/bin:${PATH}" SNAP="${accounts}" SNAP_USER_COMMON="${accounts}/common" \
    WINEPREFIX="${accounts}/common/.wine" ZWIFT_LOG="${accounts}/common/zwift.log" \
    TEST_ROOT="${accounts}" ZWIFT_NO_GUI=0 ZWIFT_POLL_INTERVAL=1 \
    ZWIFT_CDN_BASE="file://${accounts}/cdn" \
    "${root}/zwsnap-gui/target/debug/zwsnap-gui" --text-ui \
    > >(tee "${stage}/gui-accounts.log") 2>&1 &
gui_pid=$!
yarf --platform Mir "${stage}/accounts-suite" --outdir "${stage}/out/accounts" \
    2>&1 | tee "${stage}/yarf-accounts.log"
# No session is stored, so clicking a card asked the rider to log in rather than
# launching: the game must not have started, and no token file may exist.
[[ ! -f ${accounts}/window-ready && ! -f ${accounts}/game-running ]] \
    || { echo "Account picker launched without a stored session" >&2; exit 1; }
[[ ! -e ${accounts}/common/pairing-token.json ]] \
    || { echo "A token file was left behind" >&2; exit 1; }
grep -q 'asking to log in again' "${accounts}/common/zwift.log" \
    || { echo "Account picker did not ask to log in again" >&2; exit 1; }
# Exactly one account was removed by the suite.
python3 - "${accounts}/common/accounts.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as source:
    store = json.load(source)
accounts = store["accounts"]
assert len(accounts) == 1, f"expected one account left, got {len(accounts)}"
PY
touch "${accounts}/release"
kill "${gui_pid}" 2>/dev/null || true
wait "${gui_pid}" 2>/dev/null || true
gui_pid=""
