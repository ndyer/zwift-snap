//! ANT+ USB stick detection and selection for the launcher.
//!
//! Zwift reaches an ANT+ stick through the snap's `serial-port` plug: the stick
//! enumerates as a tty (`/dev/ttyUSB*` or `/dev/ttyACM*`) and the snap's
//! `libusb0.dll` shim forwards `ANT_DLL.dll`'s libusb-win32 calls to it. The
//! launcher does the detection and picks the device (there may be several serial
//! devices), then hands the choice to the shim through the `ZWIFT_ANT_DEVICE`
//! environment variable, which `libusb0.dll` reads when the game first uses ANT+.
//!
//! Selection probes each candidate with the ANT serial protocol (a system-reset
//! message; a valid ANT frame back means a stick). It is vendor-agnostic: nothing
//! here depends on a particular stick's USB name.
//!
//! The Settings dialog uses [`status`], which only enumerates and never opens a
//! device, so opening it cannot disturb a running game.

use crate::logging::Logger;
use crate::settings::snap_is_connected;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The plug the game needs to read the stick.
pub const PLUG: &str = "serial-port";

/// The environment variable the launcher sets and the shim reads: the device the
/// shim must open. An internal launcher/shim contract, never user-set.
pub const DEVICE_ENV: &str = "ZWIFT_ANT_DEVICE";

/// Where udev publishes stable serial links, and the `/dev` nodes a stick uses.
const BY_ID_DIR: &str = "/dev/serial/by-id";
const DEV_DIR: &str = "/dev";

/// The kernel tty names an ANT+ USB serial stick enumerates as.
const TTY_PREFIXES: [&str; 2] = ["ttyUSB", "ttyACM"];

/// ANT frame sync byte, the system-reset message id, and the line the stick runs.
const ANT_SYNC: u8 = 0xA4;
const ANT_RESET: u8 = 0x4A;
const BAUD: libc::speed_t = libc::B57600;
/// How long to wait for the stick to answer the reset message.
const PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// What the launcher can observe about the ANT+ stick without opening it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntStatus {
    /// Every ANT+ serial candidate found, by-id links first, then plain ttys.
    pub candidates: Vec<PathBuf>,
    /// Whether the `serial-port` plug is connected. `None` when `snapctl`
    /// cannot be run (the launcher is not inside the snap).
    pub plug_connected: Option<bool>,
}

impl AntStatus {
    /// A one-line summary for the log.
    pub fn summary(&self) -> String {
        match self.candidates.len() {
            0 => "no ANT+ serial device found".to_owned(),
            count => format!("{count} candidate(s): {}", join_paths(&self.candidates)),
        }
    }

    /// A multi-line block for the Settings dialog's status section.
    pub fn report(&self) -> String {
        let plug = match self.plug_connected {
            Some(true) => "connected".to_owned(),
            Some(false) => {
                "not connected (ANT+ will not work; run `sudo snap connect zwift:serial-port`)"
                    .to_owned()
            }
            None => "unknown (not running inside the snap)".to_owned(),
        };
        let candidates = if self.candidates.is_empty() {
            "none".to_owned()
        } else {
            join_paths(&self.candidates)
        };
        format!(
            "ANT+ (serial-port) plug: {plug}\n\
             ANT+ devices: {candidates}"
        )
    }

    /// Whether a stick is present but unusable because the plug is not connected.
    fn blocked_by_plug(&self) -> bool {
        !self.candidates.is_empty() && self.plug_connected == Some(false)
    }
}

/// Probes the running environment for the ANT+ stick and the plug that grants
/// access to it, without opening any device.
pub fn status() -> AntStatus {
    AntStatus {
        candidates: enumerate(),
        plug_connected: snap_is_connected(PLUG),
    }
}

/// The ANT+ serial candidates: by-id links first (any vendor), then plain
/// `ttyUSB*`/`ttyACM*`, de-duplicated by device so a by-id link and its target
/// node are not probed twice.
pub fn enumerate() -> Vec<PathBuf> {
    enumerate_in(Path::new(BY_ID_DIR), Path::new(DEV_DIR))
}

/// The testable core of [`enumerate`], with the directories passed in.
fn enumerate_in(by_id_dir: &Path, dev_dir: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in read_sorted(by_id_dir)
        .into_iter()
        .chain(tty_candidates(dev_dir))
    {
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            candidates.push(path);
        }
    }
    candidates
}

/// The entries of `dir`, sorted for stable output. Missing or unreadable
/// directories yield nothing, never an error.
fn read_sorted(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

/// The `ttyUSB*`/`ttyACM*` devices under `dir`, sorted for stable output.
fn tty_candidates(dir: &Path) -> Vec<PathBuf> {
    read_sorted(dir)
        .into_iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| is_ant_tty(&name.to_string_lossy()))
        })
        .collect()
}

/// Whether a tty name is an ANT+ USB serial candidate: `ttyUSB` or `ttyACM`
/// followed by digits only, so the `ttyUSB1.2` style names and the many other
/// `/dev/tty*` nodes are ignored.
fn is_ant_tty(name: &str) -> bool {
    TTY_PREFIXES.iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// The outcome of probing one candidate device.
#[derive(Debug)]
enum Probe {
    /// A valid ANT frame came back.
    Responded,
    /// The device opened but stayed silent within the timeout.
    Silent,
    /// The device could not be opened (permissions, busy, or gone).
    Unopenable(std::io::Error),
}

/// The device to hand to the shim, plus a warning when a present device is not
/// usable. Returned by [`detect_and_select`] so the launcher can refuse to claim
/// success and explain why.
#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    /// The device to set as `ZWIFT_ANT_DEVICE`, if one should be handed over.
    pub device: Option<PathBuf>,
    /// A human-readable warning when a stick is present but unusable (for
    /// example, present but not openable by this user). `None` when there is
    /// nothing worth warning about.
    pub warning: Option<String>,
}

/// Detects the stick and picks the device the shim should open. Probes each
/// candidate with the ANT protocol and returns the first that answers; if none
/// answers but there is exactly one candidate *that opened*, that candidate is
/// used anyway (a stick whose firmware is briefly slow, or a first plug-in whose
/// by-id link has not appeared yet). A candidate that cannot be opened at all —
/// the common case being `/dev/ttyUSB0` the user lacks permission for — is never
/// handed over, and [`Selection::warning`] explains it.
pub fn detect_and_select() -> Selection {
    let candidates = enumerate();
    detect_and_select_in(&candidates, probe_device)
}

/// The testable core of [`detect_and_select`], with the probe passed in.
fn detect_and_select_in(candidates: &[PathBuf], probe: impl Fn(&Path) -> Probe) -> Selection {
    let mut unopenable: Option<(PathBuf, std::io::Error)> = None;
    let mut silent: Option<PathBuf> = None;
    for path in candidates {
        match probe(path) {
            Probe::Responded => {
                return Selection {
                    device: Some(path.clone()),
                    warning: None,
                };
            }
            Probe::Silent => {
                if silent.is_none() {
                    silent = Some(path.clone());
                }
            }
            Probe::Unopenable(error) => {
                if unopenable.is_none() {
                    unopenable = Some((path.clone(), error));
                }
            }
        }
    }
    let warning = unopenable.map(|(path, error)| unopenable_message(&path, &error));
    // A lone candidate that opened but did not answer the probe is still used.
    if let [only] = candidates {
        if silent.as_deref() == Some(only) {
            return Selection {
                device: Some(only.clone()),
                warning: None,
            };
        }
    }
    Selection {
        device: None,
        warning,
    }
}

/// A warning naming a device that could not be opened, with a permission hint
/// when the error is an access denial.
fn unopenable_message(path: &Path, error: &std::io::Error) -> String {
    let hint = match error.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => {
            " — is your user in the 'dialout' group? (sudo usermod -aG dialout $USER, then log out and back in)"
        }
        _ => "",
    };
    format!(
        "{} present but not openable ({error}){hint}",
        path.display()
    )
}

/// Opens `path` as a raw 57600 8N1 serial line, sends the ANT system-reset
/// message, and classifies the result.
fn probe_device(path: &Path) -> Probe {
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return Probe::Unopenable(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path contains a NUL byte",
        ));
    };
    // SAFETY: cpath is a valid NUL-terminated path and the flags are constants.
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        // SAFETY: open just failed, so errno is set from it.
        return Probe::Unopenable(std::io::Error::last_os_error());
    }
    let answered = configure_line(fd) && exchange_reset(fd);
    // SAFETY: fd was opened above and is not used afterwards.
    unsafe { libc::close(fd) };
    if answered {
        Probe::Responded
    } else {
        Probe::Silent
    }
}

/// Puts `fd` into raw 57600 8N1 mode. Returns false if the termios calls fail.
fn configure_line(fd: libc::c_int) -> bool {
    // SAFETY: termios is a plain struct; tcgetattr fills it or fails.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut termios) } != 0 {
        return false;
    }
    // SAFETY: cfmakeraw only writes to the struct passed in.
    unsafe { libc::cfmakeraw(&mut termios) };
    termios.c_cflag |= libc::CLOCAL | libc::CREAD;
    termios.c_cflag &= !(libc::CSTOPB | libc::PARENB | libc::CSIZE);
    termios.c_cflag |= libc::CS8;
    termios.c_cc[libc::VMIN] = 0;
    termios.c_cc[libc::VTIME] = 0;
    // SAFETY: termios is initialized and fd is open.
    unsafe {
        libc::cfsetispeed(&mut termios, BAUD);
        libc::cfsetospeed(&mut termios, BAUD);
        if libc::tcsetattr(fd, libc::TCSANOW, &termios) != 0 {
            return false;
        }
        libc::tcflush(fd, libc::TCIOFLUSH);
    }
    true
}

/// Writes the system-reset frame and waits for a valid ANT frame back.
fn exchange_reset(fd: libc::c_int) -> bool {
    let frame = ant_frame(ANT_RESET, &[]);
    // SAFETY: frame is a valid buffer and fd is open for writing.
    let written = unsafe { libc::write(fd, frame.as_ptr() as *const libc::c_void, frame.len()) };
    if written != frame.len() as isize {
        return false;
    }

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut received = Vec::new();
    let mut buf = [0u8; 64];
    while let Some(timeout) = remaining_ms(deadline) {
        let mut poll_fd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll_fd points to one valid pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, timeout) };
        if ready <= 0 {
            continue;
        }
        // SAFETY: buf is a valid writable buffer and fd is open for reading.
        let read = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if read > 0 {
            received.extend_from_slice(&buf[..read as usize]);
            if ant_frame_valid(&received) {
                return true;
            }
        }
    }
    false
}

/// Milliseconds left until `deadline`, or `None` once it has passed.
fn remaining_ms(deadline: Instant) -> Option<libc::c_int> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    let millis = remaining.as_millis();
    if millis == 0 {
        None
    } else {
        Some(millis.min(libc::c_int::MAX as u128) as libc::c_int)
    }
}

/// Builds an ANT frame: sync, length (id + data), id, data, checksum.
fn ant_frame(message_id: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = vec![ANT_SYNC, (1 + data.len()) as u8, message_id];
    frame.extend_from_slice(data);
    let checksum = frame.iter().fold(0u8, |acc, byte| acc ^ byte);
    frame.push(checksum);
    frame
}

/// Whether `bytes` contains a well-formed ANT frame (sync, length, a checksum
/// that matches). Any valid frame is enough to prove a device is speaking ANT.
fn ant_frame_valid(bytes: &[u8]) -> bool {
    let mut start = 0;
    while start < bytes.len() {
        if bytes[start] != ANT_SYNC {
            start += 1;
            continue;
        }
        let Some(&length) = bytes.get(start + 1) else {
            return false;
        };
        let total = 2 + length as usize + 1; // sync, length, payload, checksum
        if start + total > bytes.len() {
            return false;
        }
        let frame = &bytes[start..start + total];
        let checksum = frame[..total - 1].iter().fold(0u8, |acc, byte| acc ^ byte);
        if checksum == frame[total - 1] {
            return true;
        }
        start += 1;
    }
    false
}

/// Joins paths for display, comma-separated.
fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Logs the ANT+ status once at startup: the candidates, or a warning when a
/// stick is present but the plug that reaches it is not connected. Only
/// enumerates — the probe that opens a device runs at launch time
/// ([`detect_and_select`]), so the stick is reset once per launch and the
/// unopenable-device warning is logged in one place.
pub fn log_startup(logger: &Logger) {
    let status = status();
    if status.blocked_by_plug() {
        logger.warning(&format!(
            "ANT+ stick: {} (serial-port plug not connected; ANT+ will not work)",
            status.summary()
        ));
    } else {
        logger.info(&format!("ANT+ stick: {}", status.summary()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "zwsnap-ant-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn touch(path: &Path) {
        std::fs::write(path, b"").unwrap();
    }

    #[test]
    fn ant_tty_names_are_recognised() {
        assert!(is_ant_tty("ttyUSB0"));
        assert!(is_ant_tty("ttyACM12"));
        assert!(!is_ant_tty("ttyUSB"));
        assert!(!is_ant_tty("ttyUSB1.2"));
        assert!(!is_ant_tty("ttyS0"));
        assert!(!is_ant_tty("ttyACMx"));
    }

    #[test]
    fn by_id_links_come_before_plain_ttys() {
        let dir = tempdir();
        let by_id = dir.join("by-id");
        let dev = dir.join("dev");
        std::fs::create_dir_all(&by_id).unwrap();
        std::fs::create_dir_all(&dev).unwrap();
        touch(&by_id.join("usb-Any_Vendor_1234-if00"));
        touch(&dev.join("ttyUSB0"));
        touch(&dev.join("ttyUSB1"));

        let candidates = enumerate_in(&by_id, &dev);
        assert_eq!(candidates.len(), 3);
        assert!(candidates[0].starts_with(&by_id));
        assert!(candidates[1].starts_with(&dev));
        assert!(candidates[2].starts_with(&dev));
    }

    #[test]
    fn no_devices_yields_no_candidates() {
        let dir = tempdir();
        let by_id = dir.join("by-id");
        let dev = dir.join("dev");
        std::fs::create_dir_all(&by_id).unwrap();
        std::fs::create_dir_all(&dev).unwrap();
        touch(&dev.join("ttyS0"));
        assert!(enumerate_in(&by_id, &dev).is_empty());
    }

    #[test]
    fn a_single_silent_candidate_is_selected() {
        let candidates = vec![PathBuf::from("/dev/ttyUSB0")];
        let selection = detect_and_select_in(&candidates, |_| Probe::Silent);
        assert_eq!(selection.device, Some(PathBuf::from("/dev/ttyUSB0")));
        assert!(selection.warning.is_none());
    }

    #[test]
    fn the_first_answering_candidate_wins() {
        let candidates = vec![PathBuf::from("/dev/ttyUSB0"), PathBuf::from("/dev/ttyUSB1")];
        let selection = detect_and_select_in(&candidates, |path| {
            if path.ends_with("ttyUSB1") {
                Probe::Responded
            } else {
                Probe::Silent
            }
        });
        assert_eq!(selection.device, Some(PathBuf::from("/dev/ttyUSB1")));
        assert!(selection.warning.is_none());
    }

    #[test]
    fn several_silent_candidates_select_nothing() {
        let candidates = vec![PathBuf::from("/dev/ttyUSB0"), PathBuf::from("/dev/ttyUSB1")];
        let selection = detect_and_select_in(&candidates, |_| Probe::Silent);
        assert_eq!(selection.device, None);
        assert!(selection.warning.is_none());
    }

    #[test]
    fn an_unopenable_single_candidate_is_not_handed_over() {
        let candidates = vec![PathBuf::from("/dev/ttyUSB0")];
        let denied = || Probe::Unopenable(std::io::Error::from_raw_os_error(libc::EACCES));
        let selection = detect_and_select_in(&candidates, |_| denied());
        assert_eq!(selection.device, None);
        let warning = selection.warning.expect("a warning is expected");
        assert!(warning.contains("not openable"));
        assert!(warning.contains("dialout"));
    }

    #[test]
    fn several_unopenable_candidates_select_nothing_and_warn() {
        let candidates = vec![PathBuf::from("/dev/ttyUSB0"), PathBuf::from("/dev/ttyUSB1")];
        let denied = || Probe::Unopenable(std::io::Error::from_raw_os_error(libc::EACCES));
        let selection = detect_and_select_in(&candidates, |_| denied());
        assert_eq!(selection.device, None);
        assert!(selection.warning.is_some());
    }

    #[test]
    fn a_non_permission_open_error_has_no_dialout_hint() {
        let path = PathBuf::from("/dev/ttyUSB0");
        let gone = std::io::Error::from_raw_os_error(libc::ENOENT);
        let message = unopenable_message(&path, &gone);
        assert!(message.contains("not openable"));
        assert!(!message.contains("dialout"));
    }

    #[test]
    fn a_responding_candidate_wins_over_an_unopenable_one() {
        let candidates = vec![PathBuf::from("/dev/ttyUSB0"), PathBuf::from("/dev/ttyUSB1")];
        let selection = detect_and_select_in(&candidates, |path| {
            if path.ends_with("ttyUSB0") {
                Probe::Unopenable(std::io::Error::from_raw_os_error(libc::EACCES))
            } else {
                Probe::Responded
            }
        });
        assert_eq!(selection.device, Some(PathBuf::from("/dev/ttyUSB1")));
        assert!(selection.warning.is_none());
    }

    #[test]
    fn the_reset_frame_has_a_valid_checksum() {
        let frame = ant_frame(ANT_RESET, &[]);
        assert_eq!(&frame[..3], &[ANT_SYNC, 0x01, ANT_RESET]);
        assert!(ant_frame_valid(&frame));
    }

    #[test]
    fn a_valid_response_frame_is_accepted() {
        // A response to the reset message: id 0x01, echoing the reset id 0x4A.
        let response = ant_frame(0x01, &[ANT_RESET, 0x00]);
        assert!(ant_frame_valid(&response));
    }

    #[test]
    fn a_bad_checksum_is_rejected() {
        let mut frame = ant_frame(ANT_RESET, &[]);
        let last = frame.len() - 1;
        frame[last] ^= 0xFF;
        assert!(!ant_frame_valid(&frame));
    }

    #[test]
    fn noise_before_a_frame_is_skipped() {
        let mut bytes = vec![0x00, 0xFF, ANT_SYNC ^ 0x01];
        bytes.extend_from_slice(&ant_frame(0x01, &[0x00, 0x00]));
        assert!(ant_frame_valid(&bytes));
    }

    #[test]
    fn a_stick_without_the_plug_is_blocked() {
        let status = AntStatus {
            candidates: vec![PathBuf::from("/dev/ttyUSB0")],
            plug_connected: Some(false),
        };
        assert!(status.blocked_by_plug());
        assert!(status.report().contains("not connected"));
    }
}
