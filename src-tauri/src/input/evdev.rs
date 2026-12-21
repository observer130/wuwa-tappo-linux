//! Low-level Linux evdev protocol, ioctls and device discovery.
//!
//! Device ownership and event semantics live in `devices.rs`; this module only
//! reads `/dev/input/event*` and asks the kernel for current device state.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::mem::size_of;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

pub(crate) const EV_SYN: u16 = 0;
pub(crate) const EV_KEY: u16 = 1;
pub(crate) const EV_REL: u16 = 2;
pub(crate) const EV_ABS: u16 = 3;
pub(crate) const SYN_REPORT: u16 = 0;
pub(crate) const SYN_DROPPED: u16 = 3;
pub(crate) const REL_X: u16 = 0x00;
pub(crate) const REL_Y: u16 = 0x01;
pub(crate) const ABS_X: u16 = 0x00;
pub(crate) const ABS_Y: u16 = 0x01;
pub(crate) const ABS_Z: u16 = 0x02;
pub(crate) const ABS_RZ: u16 = 0x05;
pub(crate) const ABS_GAS: u16 = 0x09;
pub(crate) const ABS_BRAKE: u16 = 0x0a;
pub(crate) const ABS_HAT0X: u16 = 0x10;
pub(crate) const ABS_HAT0Y: u16 = 0x11;

/// Linux `KEY_MAX`; `EVIOCGKEY` covers codes `0..=KEY_MAX`.
pub(crate) const KEY_MAX: u16 = 0x2ff;
/// `(KEY_MAX + 1 + 7) / 8`, matching `KEY_CNT / 8` (96 bytes on Linux).
pub(crate) const KEY_BITMAP_BYTES: usize = (KEY_MAX as usize + 1).div_ceil(8);

/// One decoded input_event without its timestamp, which the monitor never
/// needs. Time is deliberately dropped at the boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawEvent {
    pub(crate) type_: u16,
    pub(crate) code: u16,
    pub(crate) value: i32,
}

#[repr(C)]
struct InputEvent {
    _time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

/// One read buffer holding 64 input_event records.
pub(crate) const READ_BUFFER_BYTES: usize = size_of::<InputEvent>() * 64;

#[repr(C)]
pub(crate) struct PollFd {
    pub(crate) fd: libc::c_int,
    pub(crate) events: libc::c_short,
    pub(crate) revents: libc::c_short,
}

#[repr(C)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// Linux `_IOC` encoding for `_IOR('E', nr, size)`. `_IOC_READ` is 2,
/// type/nr/size live at shifts 8/0/16, and direction at bit 30.
const fn ior_request(type_: u8, nr: u8, size: usize) -> u64 {
    (2_u64 << 30) | ((size as u64) << 16) | ((type_ as u64) << 8) | (nr as u64)
}

/// `EVIOCGKEY(len)` is `_IOR('E', 0x18, len)`. With the full `KEY_CNT`
/// bitmap (`len = 96`) on x86_64 the request encodes to `0x80604518`.
const EVIOCGKEY_REQUEST: u64 = ior_request(b'E', 0x18, KEY_BITMAP_BYTES);

/// Decode complete `input_event` records, ignoring a trailing partial record.
pub(crate) fn decode_events(bytes: &[u8]) -> Vec<RawEvent> {
    bytes
        .chunks_exact(size_of::<InputEvent>())
        .map(|chunk| {
            let event = unsafe { std::ptr::read_unaligned(chunk.as_ptr() as *const InputEvent) };
            RawEvent {
                type_: event.type_,
                code: event.code,
                value: event.value,
            }
        })
        .collect()
}

fn open_device(path: &Path) -> Option<File> {
    let file = OpenOptions::new().read(true).open(path).ok()?;
    unsafe {
        let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    Some(file)
}

fn abs_info(file: &File, code: u16) -> Option<InputAbsInfo> {
    let mut info = InputAbsInfo {
        value: 0,
        minimum: 0,
        maximum: 0,
        fuzz: 0,
        flat: 0,
        resolution: 0,
    };
    let request = ior_request(b'E', 0x40 + code as u8, size_of::<InputAbsInfo>());
    let result = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            request as libc::c_ulong,
            &mut info as *mut InputAbsInfo,
        )
    };
    (result == 0).then_some(info)
}

fn abs_range(file: &File, code: u16) -> Option<(i32, i32)> {
    let info = abs_info(file, code)?;
    (info.maximum > info.minimum).then_some((info.minimum, info.maximum))
}

/// Current value of an analog axis (`EVIOCGABS`). Returns `None` when the
/// device does not expose a usable range for that axis.
pub(crate) fn abs_value(file: &File, code: u16) -> Option<i32> {
    let info = abs_info(file, code)?;
    (info.maximum > info.minimum).then_some(info.value)
}

fn trigger_ranges(file: &File) -> [[i32; 2]; 2] {
    [
        abs_range(file, ABS_Z)
            .or_else(|| abs_range(file, ABS_GAS))
            .map_or([0, 255], |(minimum, maximum)| [minimum, maximum]),
        abs_range(file, ABS_RZ)
            .or_else(|| abs_range(file, ABS_BRAKE))
            .map_or([0, 255], |(minimum, maximum)| [minimum, maximum]),
    ]
}

/// Read the current `EVIOCGKEY` bitmap for a device.
///
/// `EVIOCGKEY(len)` returns the current pressed/released state of every
/// `KEY_*`/`BTN_*` code up to `KEY_MAX` as a bitset. It is the documented
/// evdev synchronization mechanism after `SYN_DROPPED` (see
/// `Documentation/input/event-codes.rst`): the kernel bitmap is authoritative
/// for keys and buttons, unlike the discarded queued events. The caller
/// allocates exactly `KEY_CNT / 8` bytes (`96`).
pub(crate) fn read_key_bitmap(file: &File) -> Option<Vec<u8>> {
    let mut bitmap = vec![0u8; KEY_BITMAP_BYTES];
    let result = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            EVIOCGKEY_REQUEST as libc::c_ulong,
            bitmap.as_mut_ptr().cast::<libc::c_void>(),
        )
    };
    (result == 0).then_some(bitmap)
}

pub(crate) struct OpenedDevice {
    pub(crate) path: PathBuf,
    pub(crate) file: File,
    pub(crate) trigger_ranges: [[i32; 2]; 2],
}

/// Open newly appeared `/dev/input/event*` nodes, remembering their paths in
/// `known`. A removed device is removed from `known` so a re-plug at the same
/// path is opened as a fresh device with empty state.
pub(crate) fn scan_devices(known: &mut BTreeSet<PathBuf>) -> Vec<OpenedDevice> {
    let mut opened = Vec::new();
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return opened;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("event"))
        {
            continue;
        }
        if known.contains(&path) {
            continue;
        }
        if let Some(file) = open_device(&path) {
            let trigger_ranges = trigger_ranges(&file);
            known.insert(path.clone());
            opened.push(OpenedDevice {
                path,
                file,
                trigger_ranges,
            });
        }
    }
    opened
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eviocgkey_request_encodes_the_full_key_bitmap_read() {
        assert_eq!(KEY_MAX, 0x2ff);
        assert_eq!(KEY_BITMAP_BYTES, 96);
        // _IOR('E', 0x18, 96) = (2 << 30) | (96 << 16) | ('E' << 8) | 0x18.
        assert_eq!(EVIOCGKEY_REQUEST, 0x8060_4518);
    }

    #[test]
    fn eviocgabs_request_matches_linux_absinfo_encoding() {
        // _IOR('E', 0x40 + ABS_X, 24) on x86_64 is the historical 0x80184540.
        assert_eq!(
            ior_request(b'E', 0x40 + ABS_X as u8, size_of::<InputAbsInfo>()),
            0x8018_4540
        );
    }

    #[test]
    fn decode_events_reads_aligned_records_and_drops_partial_tail() {
        assert!(decode_events(&[]).is_empty());
        let size = size_of::<InputEvent>();
        let mut bytes = vec![0u8; size * 2 + 3];
        // Two zero events decode as EV_SYN SYN_REPORT with value 0; a trailing
        // partial record is ignored instead of read past the buffer.
        let events = decode_events(&bytes);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].type_, EV_SYN);
        assert_eq!(events[0].code, SYN_REPORT);
        assert_eq!(events[0].value, 0);
        bytes.truncate(size);
        assert_eq!(decode_events(&bytes).len(), 1);
    }
}
