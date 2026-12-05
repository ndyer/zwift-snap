# Preface

The snap packaging details that are easy to break: pruning and its guards, build
ordering, the version part, stage-package auditing, the local Wine source, Wine
prerequisite installation, and the confinement/layout decisions. Read the relevant
subsection before editing `snap/snapcraft.yaml` or `snap/prune-closure.sh`.

IMPORTANT: Read the `.kb/agents.md` file.


# Concepts

## Pruning

The wine part aggressively prunes (man pages, locales, wine's build
toolchain, ~776 static import libraries, plus everything unreachable via the
`snap/prune-closure.sh` closure walk). Guards in `runtime-prune`'s `override-prime` fail
the build on over-pruning (runtime file missing) or a stale prime directory. Bump the
`v<N>` comment there when editing `prune-closure.sh`, otherwise craft-parts will not
re-run the prime step.

`prune-closure.sh` also removes the launcher's WebKit-borne data trees:
`usr/share/locale` (~170 languages of gettext catalogs), `usr/share/man`,
`usr/share/xml/iso-codes` and `usr/share/iso-codes` (ISO databases in XML/JSON).
Nothing reads them — the launcher is English-only, calls no gettext, and wine's
own translations are build-time-only (`opt/wine-devel/share/wine/nls` is NOT
pruned; it is wine's runtime NLS data).

The walk is the slowest step of the build, so `prune-closure.sh` caches three
things: the `readelf -d` output per file (`needed_cache`), the existence probe per
`directory/name` pair (`exists_cache`) and the `readlink -f` target per symlink
(`resolve_cache`). The caches matter because a library imported by hundreds of
files is offered to `add_root` hundreds of times: without the symlink cache every
repeat forked `readlink`, which alone was most of the runtime. Keep the caches when
editing the walk — the per-call work is cheap but the repetition is not. The
removal total (`prune-closure: removed N files, M bytes`) is a good regression
check: it should be ~430 files / ~324 MB.

## Version part

`version-generator` (`plugin: nil`) sets the snap version from
`git describe --tags --always --dirty`, run against `${CRAFT_PROJECT_DIR}`. Its
`source` is the `snap/version-generator/` directory, which holds only a `README.md`
marker and no content the part uses.

The part needs a source that is *dirty on every build*: craft-parts re-runs a step
only when the part is dirty, and a local source is the only thing that can be
dirtied on demand (a git source is never re-pulled). The `build` action in
`.workshop/zwift-snap.yaml` therefore runs `touch snap/version-generator/README.md`
before `snapcraft pack`. Do not delete that file or the `touch` line, or the snap
version silently stops tracking the tags.

The source used to be `.` (the whole project). craft-parts' local-source handler
walks the source and `os.lstat`s every entry to decide whether to re-pull, skipping
only the lifecycle directories (`parts`, `stage`, `prime`, `overlay`), so every
build walked and re-hardlinked all of `/project` — `wine-src/`, `.ccache/` and the
cargo `target/` trees included. Nothing in the version comes from the source
contents, so shrinking it to one marker file changes no behaviour.

## Stale prime after removing a part

Both guards above say to run the `clean` action, but that reinstalls the build environment and rebuilds Wine from scratch
(tens of minutes). A part deleted from `snapcraft.yaml` leaves
its output in `prime/` and `stage/` and its tree in `parts/` forever, because
snapcraft cannot clean a part it no longer knows about, and every later build then
fails the stale-prime guard with e.g.
`prune guard: bin/runfromprocess-rs.exe is a build-time-only file and must not be primed`.
Delete the orphaned files and the orphaned part directory by hand instead
(`sudo rm -f prime/bin/<file> stage/bin/<file>; sudo rm -rf parts/<part>`) and
rebuild: only the later parts restage, Wine is skipped. Check with
`unsquashfs -l <snap> | grep <name>` that nothing stale ships.

## Build ordering

`runtime-prune` depends on Wine, the Rust launcher, the runtime helpers and the Windows helpers; GPU cleanup follows it. Never make Wine depend on the
launcher just to order pruning: this invalidates Wine's build on every launcher change.

## Windows binaries

`zwsnap-helpers/` is cross-compiled by the `zwsnap-helpers`
part. The two Rust helpers use rustup's `x86_64-pc-windows-gnu` target (not
snapcraft's Rust plugin, which builds for the host); `libusb0.dll` (the ANT+
shim) is compiled from C with `x86_64-w64-mingw32-gcc` in the same part. The
binaries land in `bin/` and are on `runtime-prune`'s must-exist list, so removing
one there fails the build instead of shipping a snap whose launcher cannot start
the game or bridge ANT+.

## Do not prune

Do not prune `usr/lib/*/samba` (ntlm_auth needs it) and the nss libraries
listed in the `lint.ignore` block of `snap/snapcraft.yaml` (dlopened by name).

## Stage only what ships

A stage-package whose files are not in the final prime
tree is dead weight, and the two mechanisms that delete files make this easy to get
wrong. The `gpu-2604` part runs `gpu-2604-cleanup mesa-2604` after `runtime-prune` and
deletes everything the Mesa content snap provides, which includes the X11 and Wayland
client libraries (`lists/mesa-2604.amd64.list`), so `libwayland-client0`,
`libwayland-egl1`, `libx11-6`, `libxext6`, `libxfixes3` and `libxxf86vm1` are
deliberately *not* staged: wine's `winex11.so`/`winewayland.so` resolve them from
`/snap/zwift/current/gpu-2604/mesa-2604` at runtime, which needs the `gpu-2604` plug
connected (an absent `libX11.so.6` in `prime/` is therefore expected, not a pruning
bug). `libxkbcommon0`/`libxkbregistry0` are not in that list and must stay staged.
`prune-closure.sh` deletes the rest of the unreachable closure (e.g. `libGLU`, and
`libsdl2-2.0-0`, whose only copy lands in a private `sdl2-classic/` directory that is
not on the library search path), so check a package's files in `prime/` before adding
it. Audit per package against `prime/`, not `dpkg -L`: craft-parts extracts
stage-packages into a part tree without registering them with the host's dpkg, so
`dpkg -L` cannot enumerate 14 of them here.

## xdg-open and external links

`xdg-utils` must **not** be staged. The base ships `/usr/bin/xdg-open` as a few lines
that `exec snapctl user-open "$@"`; `snapctl` forwards the URL to snapd's user
session daemon, which runs the *host's* `xdg-open`, and this is what makes a link in
the launcher's WebKit panel open in the user's browser. It needs the `desktop` plug
(connected on this snap). A staged `xdg-utils` puts a second `xdg-open` in
`$SNAP/usr/bin`, which precedes `/usr/bin` on `PATH` and therefore shadows the proxy:
the stock script tries to resolve the URL inside the snap, and — the real trap — it
exits 0 even when that fails, so a broken link looks like a success and nothing is
logged. Wine's `winebrowser` and the launcher's `xdg-open` lookups go through the
same proxy, so they also benefit from it being the only copy. To test the
path, put a logging `xdg-open` on the *host* and run
`snap run --shell zwift -c 'snapctl user-open https://example.com'`; snapd's own
`tests/main/xdg-open` does the same thing with a `mount --bind`.

## Wine source

The `wine` part builds the local checkout `/project/wine-src`
(`source: /project/wine-src`, `source-type: local`), a clone of
[ndyer/wine](https://github.com/ndyer/wine) (fork of wine-mirror/wine) on its
`zwift-snap` branch. The clone is made for you: the `setup-project` hook of
the workshop SDK runs `fetch-wine.sh` at every launch and applied refresh (see
`.workshop/.kb/workshop-usage.md`), shallow and single-branch, which is enough because
`source-type: local` needs no git history to build. A hook-made clone has no tags, so
use `ZWIFT_WINE_DEPTH=0` in a fresh workshop when the release procedure has to tag
`wine-src`. Commit and push there first: the snap builds whatever
that working tree holds, dirty or not. Local sources are copied into
`parts/wine/build` (`config.status` has `srcdir = .`) while `parts/wine/src`
hardlinks `/project/wine-src`, so editing `wine-src/` does *not* change the copies
the build tree compiles from. To compile-check a Wine patch in minutes, copy the
changed file into the matching `parts/wine/build` path and run
`sudo make -C parts/wine/build/dlls/<dir>` (`make -C dlls/<dir> unix` does not exist).
Any repull of the part — for example when a property such as `stage-packages`
changes — prunes files it does not find in the source, which deletes every object
file and `.so` in `parts/wine/build` and silently turns the next build into a full
Wine rebuild rather than an incremental one. Confirm with
`find parts/wine/build -name '*.o' | wc -l` before starting a build you expect to be
quick. A full rebuild costs tens of minutes, not hours: `make -j22` on this
22-core machine compiles roughly 1000 objects per minute, so a from-scratch build
is done well inside half an hour. Do not put off a Wine fix over the build time. With a
warm ccache it is far quicker — a full rebuild of all ~8600 objects (build
directory wiped, so everything recompiled) took about 2½ minutes of `make -j22`,
~3 minutes for the whole build step. So a warm-ccache rebuild is a few minutes, not
tens; only the first build after a `clean` pays the cold cost.

## Wine runtime

New-style WoW64 has no `wine64` binary or i386 Unix packages;
32-bit Windows programs use `lib/wine/i386-windows`, which this build does not
ship (see the `--enable-archs=x86_64` note). Check the Wine prerequisite steps
(`d3dcompiler_47`, `renderer=vulkan`) on a desktop. The runtime is not a
separate content snap: existing core24 Wine runtime libraries do not match this
build, and splitting it adds a snap without reducing the total download.

## Wine prerequisite installation

The launcher installs both prerequisites itself now; the snap no longer ships
`winetricks`. `install_prerequisites` (`zwsnap-gui/src/install.rs`) fetches the
Microsoft `d3dcompiler_47` cab, verifies its length and CRC32, extracts
`d3dcompiler_47.dll` with `cabextract` and renames it into `system32`, then
writes the two registry keys (`DllOverrides` and the Direct3D `renderer=vulkan`)
with `wine regedit`. `cabextract` is a stage-package for exactly this; there is
no `unzip`.

The step is skipped only when the launcher's own marker
(`system32/d3dcompiler_47.dll.native`, `D3DCOMPILER_PROOF`) is present — *not*
when the DLL is. `wineboot` seeds `system32` with Wine's builtin
`d3dcompiler_47.dll` before the launcher runs, so the DLL's mere presence says
nothing about whether the native compiler and its `native` override were ever
installed. Probing the DLL alone silently skips the whole step (no download, no
extract, no override) and leaves the game on Wine's builtin shader compiler,
which renders slowly. The marker is written last, once both the DLL and the
override are in place.

`.NET Framework 4.8` (`dotnet48`) and `WebView2` (`webview2`) are not
installed: they existed for Zwift's own `ZwiftLauncher.exe` (a .NET launcher
hosting a WebView2 UI), which the launcher shim replaces and nothing runs any
more. The game is a native 64-bit binary and needs neither.

## Bluetooth

The `zwift-snap` wine branch implements the BLE
advertisement watcher (`adv_watcher_Start` in
`dlls/windows.devices.bluetooth/advertisement.c`, LE-only discovery) and GATT on top
of winebth. Upstream wine 11.21 stubs the watcher with `E_NOTIMPL`, so check this
when moving the part to another branch or tag.

The `zwift` app additionally declares the `bluetooth-control` plug (a snapd built-in with
`deny-auto-connection: true`) on its own `plugs` list, *not* the shared `&plugs` anchor, so
`wine` and `winecfg` do not get it. It is strictly opt-in (`sudo snap connect
zwift:bluetooth-control`) and grants `CAP_NET_ADMIN`, which the launcher's `bt_tuning`
module uses to re-tighten the LE connection interval of a freshly connected heart-rate belt
(see `zwsnap-gui/.kb/bluetooth-connection-interval.md`).

## Serial port (ANT+)

The `zwift` app declares the `serial-port` plug (a snapd built-in,
`deny-auto-connection: true`) on its own `plugs` list, *not* the shared `&plugs`
anchor, for the same reason as `bluetooth-control`: only the launcher starts the
game, and only the game reads the ANT+ USB stick. It is strictly opt-in.

Unlike Bluetooth, the slot is **not declared in this snap** and cannot be: `serial-port`
slots may only come from a gadget or, on classic Ubuntu, from snapd's hotplug subsystem.
The ANT+ stick is a USB serial device (`/dev/ttyUSB*`, `/dev/ttyACM*`), which
`serial_port.go`'s `HotplugDeviceDetected` recognises and turns into a host-provided slot
whose name snapd derives from the stick's USB model. Hotplug is off by default, so the
host must run `sudo snap set system experimental.hotplug=true` (classic; `core` on Ubuntu
Core) once, then the stick must be plugged in and the slot connected:

```shell
snap interface serial-port          # list the slot snapd created for the stick
sudo snap connect zwift:serial-port snapd:<slot-name>
```

The connection is remembered for the stick across replugging, but not across a snap
reinstall. There is no gadget/static slot path, so hotplug is the only way the stick
works. See `README.md` §ANT+ and `.kb/verification.md` for the manual-only test.

Reaching the device is only half of it: Zwift's ANT+ stack is `ANT_DLL.dll`, built
against the libusb-win32 0.1 API, which Wine has no driver for. The snap therefore
ships `libusb0.dll` (see `zwsnap-helpers/.kb/windows-helpers.md`) that answers those
`usb_*` calls over the stick's serial device and is copied next to `ZwiftApp.exe` at
launch. The launcher detects the stick (enumerating `/dev/serial/by-id/*` and
`/dev/ttyUSB*`/`/dev/ttyACM*`, then probing each with the ANT protocol) and passes the
chosen device to the shim through the `ZWIFT_ANT_DEVICE` environment variable; see
`zwsnap-gui/.kb/ant-detection.md`. Nothing is pinned to a particular stick's USB name.

## Screen inhibit

The `zwift` app declares `screen-inhibit-control` (auto-connected) so that the wine
and GTK inhibit calls (`org.freedesktop.ScreenSaver.Inhibit` /
`org.gnome.SessionManager.Inhibit`) reach the session bus; under strict confinement
they are otherwise denied by AppArmor, and the denial is silent. Without it a ride
produces no keyboard/mouse input, the compositor's idle timer is never reset and the
screensaver blanks over the game. As with `bluetooth-control`, it is on the `zwift`
app's own `plugs`, not the shared `&plugs` anchor, because the launcher (run under
this profile) is what starts the game.

## pkgproxy

pkgproxy caches apt and snap downloads in the workshop; the base snap,
https sources and the wine git clone are not cached. The `stats` action shows
the savings.

## Confinement and layouts

- **absolute RUNPATH**: some staged libraries find a private helper directory
  through an absolute RUNPATH (`pulseaudio`, `libproxy`); inside the snap that path
  points at the base snap, so the directory must be on `LD_LIBRARY_PATH`, which
  `wine-env.sh` sets (`zwsnap-runtime/.kb/wine-env-bootstrap.md`). A missing
  `libpxbackend-1.0.so` is this and not a missing stage-package: `libproxy1v5`
  ships it, in `usr/lib/x86_64-linux-gnu/libproxy`.
- **No `home` plug**: wine user folders live inside the wine prefix
  (`~/snap/zwift/common/.wine/drive_c/users/<user>/`); the launcher replaces links
  to the real home with private directories at every start.
- **No system icon theme / bundled icons, and no gdk-pixbuf SVG loader / no
  gecko/mono**: the launcher's controls carry their own icons, vendored from
  Tabler (MIT) and compiled into the binary as a GResource
  (`zwsnap-gui/.kb/icons.md`), so the snap no longer ships an icon theme.
  `adwaita-icon-theme` arrives transitively with `libgtk-4-1`; `snap/prune-closure.sh`
  deletes `usr/share/icons/Adwaita` (icons **and** cursors) and the runtime-prune
  guard fails the build if it survives. `librsvg2-2` stays: GTK4 renders the
  bundled SVG icons through librsvg directly, so no gdk-pixbuf SVG loader is
  staged and gdk-pixbuf itself still cannot load SVG. mshtml/mscoree are disabled
  at wineboot (`WINEDLLOVERRIDES`).
- **glycin layouts**: `layout:` in snapcraft.yaml bind-mounts the glycin loader
  directories because GTK image loading uses absolute paths from its config.
- **gtk data at runtime**: `wine-env.sh` generates the gdk-pixbuf loaders cache and
  the mime cache per snap revision, and compiles glib schemas at build time
  (`glib-compile-schemas` in override-prime). Keep these runtime data available for GTK.
