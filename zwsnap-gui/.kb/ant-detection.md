# Preface

How the launcher detects the ANT+ USB stick, selects the device, and hands it to the
game's ANT stack: the enumeration, the protocol probe, the `ZWIFT_ANT_DEVICE` handoff,
and where the result appears. Read this before changing `zwsnap-gui/src/ant.rs`, the ANT+
lines in `launch.rs`, or the shim's device selection in `zwsnap-helpers/shim/libusb0.c`.

IMPORTANT: Read the `.kb/agents.md` file.


# Concepts

## Detection in the launcher, handoff by environment

The launcher runs in the snap with the `serial-port` plug and spawns wine, so it does the
detection and selection; the shim stays a dumb opener. The chosen device reaches the game
through the `ZWIFT_ANT_DEVICE` environment variable, set on the game's `Command` in
`launch.rs`:

```
launcher: detect_and_select() -> /dev/ttyUSB0
          spawn wine with ZWIFT_ANT_DEVICE=/dev/ttyUSB0
game: ZwiftApp.exe -> ANT_DLL.dll -> libusb0.dll -> opens /dev/ttyUSB0
```

The environment is the only workable channel: `libusb0.dll` is loaded by `ANT_DLL.dll`
only when the game first uses ANT+, long after wine started, so the selection has to be
inherited at spawn time. `ZWIFT_ANT_DEVICE` is an internal launcher/shim contract, never
user-set: the launcher always detects and selects, so there is no manual device override.

## Enumeration and selection

- `enumerate()` — no device I/O: every `/dev/serial/by-id/*` link (any vendor) first,
  then `/dev/ttyUSB*`/`/dev/ttyACM*` (digits only, so `ttyUSB1.2` and the rest of
  `/dev/tty*` are ignored), de-duplicated by canonical path so a by-id link and its
  target node are not listed twice.
- `detect_and_select()` — enumerate, then probe each candidate with the ANT serial
  protocol and return the first that answers. The probe opens the tty raw at 57600 8N1,
  sends the system-reset message (`A4 01 4A <checksum>`), and waits up to 200 ms for a
  well-formed ANT frame (sync `A4`, length, matching checksum). If none answers but
  exactly one candidate *opened* (silent), that candidate is used anyway — a stick whose
  firmware is briefly slow, or a first plug-in whose by-id link has not appeared yet. A
  candidate that could not be opened at all is never handed over. The probe closes the
  tty before wine starts, so the game opens it fresh.

This is vendor-agnostic: nothing depends on a stick's USB name. The exact reset/response
bytes still want confirmation on real hardware (see `.kb/verification.md`); the probe
accepts any valid ANT frame, so it does not rely on a specific response id.

## Openability (the `dialout` group)

The probe distinguishes three outcomes: a stick that **answers**, one that opens but is
**silent**, and one that **cannot be opened** at all. The last is the common failing case:
`/dev/ttyUSB0` is `root:dialout` mode `0660`, and the `serial-port` interface only grants
the AppArmor/cgroup allowance — the Unix group bits still apply, so a user not in
`dialout` gets `EACCES`. Wine then surfaces the port but the game's open fails and Zwift
reports no ANT+ dongle.

When the first candidate is unopenable the launcher logs a warning naming the device and
(when the error is an access denial) the fix:

```
ANT+ stick: /dev/ttyUSB0 present but not openable (Permission denied) — is your user in the 'dialout' group? (sudo usermod -aG dialout $USER, then log out and back in)
```

and does not hand the device to the game. For the workshop, the SDK `setup-base` hook
runs `usermod -aG dialout workshop`; see `.workshop/.kb/workshop-usage.md`.

## Where it appears

- The launcher log: `ant::log_startup` runs from `Runtime::prepare` and logs the
  candidates (a warning when a stick is present but `serial-port` is not connected);
  it only enumerates — the probe that opens a device runs once, at launch, where
  `launch.rs` logs the selected device or the unopenable-device warning.
- The Settings dialog: `fill_status` in `gui/settings.rs` appends `AntStatus::report()`
  next to the `bluez` plug line. It uses `status()`, which only enumerates — never opens
  a device — so opening Settings cannot disturb a running game.

## Testing

`enumerate_in` and `select` take their directories/probe as parameters, so the tests in
`ant.rs` exercise device ordering, de-duplication, the single-candidate fallback, and the
ANT frame builder/parser without a real stick or snap. `probe_device` itself needs a
device; it is the thin OS layer around the tested `configure_line`/`exchange_reset`/
`ant_frame_valid` helpers.
