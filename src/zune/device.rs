//! Finding Zunes on USB, opening a session, the MTPZ handshake, and space.
//!
//! A Zune is not a mounted volume. Media Ferry names it `zune://<USB serial>`,
//! and its player id is `zune-<USB serial>`. Every call here opens the device,
//! does its work and closes it again, so nothing holds the Zune between tasks
//! and it can be unplugged whenever no task is running.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use squirt_mtp::container::op;
use squirt_mtp::dataset::{DeviceInfo, Reader};
use squirt_mtp::device::read_value;
pub use squirt_mtp::device::AnyValue;
use squirt_mtp::devices::{self, FoundZune, ZuneModel};
use squirt_mtp::mtpz::{self, MtpzError, MtpzKeys};
use squirt_mtp::transport::{Transport, TransportError};

use super::keys;

pub const URI_PREFIX: &str = "zune://";
pub const SERIAL_PREFIX: &str = "zune-";
const DISABLE_TRUSTED_FILES_OPERATIONS: u16 = 0x9215;
/// Restarts a Zune HD.
const RESTART: u16 = 0x9204;
const USAGE_TTL: Duration = Duration::from_secs(30);

/// Which Zune it is, from its USB product id. A classic Zune (30, 4/8/16,
/// 80/120) does not say which one it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Hd,
    Classic,
}

impl Model {
    /// The name shown for the player.
    pub fn name(self) -> &'static str {
        match self {
            Model::Hd => "Zune HD",
            Model::Classic => "Zune",
        }
    }

    fn from_squirt(m: ZuneModel) -> Self {
        match m {
            ZuneModel::Hd => Model::Hd,
            ZuneModel::Classic => Model::Classic,
        }
    }
}

/// A Zune on the bus right now.
#[derive(Debug, Clone)]
pub struct Found {
    pub serial: String,
    pub model: Model,
}

impl Found {
    pub fn uri(&self) -> String {
        uri(&self.serial)
    }
}

pub fn uri(serial: &str) -> String {
    format!("{URI_PREFIX}{serial}")
}

/// The USB serial in a `zune://` path (anything after it is ignored).
pub fn serial_of(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(URI_PREFIX)?;
    let serial = rest.split('/').next().unwrap_or(rest);
    (!serial.is_empty()).then_some(serial)
}

pub fn is_zune_path(path: &str) -> bool {
    path.starts_with(URI_PREFIX)
}

/// A serial for a Zune that reports none: its USB location, which holds for as
/// long as it stays in the same port.
fn serial_for(z: &FoundZune) -> String {
    z.serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("usb-{}-{}", z.info.bus_id(), z.info.device_address()))
}

fn bus() -> Vec<FoundZune> {
    let zunes = devices::find_zunes().unwrap_or_default();
    super::listing::keep_only(&zunes.iter().map(serial_for).collect::<Vec<_>>());
    zunes
}

/// What macOS says of a Zune it shows on the bus but has not set up, as can
/// happen when it is plugged in again.
const NO_INTERFACE: &str = "interface not found";

/// The Zune is on the bus but its USB link doesn't answer: what a reset fixes.
fn not_answering(e: &ZuneError) -> bool {
    match e {
        ZuneError::Open(m) | ZuneError::Protocol(m) => {
            ["0xe00002ed", "timeout waiting for read", NO_INTERFACE]
                .iter()
                .any(|sign| m.contains(sign))
        }
        _ => false,
    }
}

/// Resets the Zune with this serial on USB, as unplugging and plugging it in
/// would (macOS: `USBDeviceReEnumerate`), then waits for it to come back.
/// True when it is on the bus again.
pub fn usb_reset(serial: &str) -> bool {
    use nusb::MaybeFuture;
    let _span = crate::trace::span("zune.usb_reset");
    let Some(z) = bus().into_iter().find(|z| serial_for(z) == serial) else {
        return false;
    };
    let reset = z.info.open().wait().and_then(|d| d.reset().wait());
    // Windows (WinUSB) has no USB reset: only a replug helps there
    if matches!(&reset, Err(e) if e.kind() == nusb::ErrorKind::Unsupported) {
        return false;
    }
    if crate::trace::enabled() {
        crate::trace::mark(&format!("zune.usb_reset {:?}", reset.as_ref().err()));
    }
    // the device leaves the bus and comes back under a new connection
    std::thread::sleep(std::time::Duration::from_secs(2));
    for _ in 0..20 {
        if bus().iter().any(|z| serial_for(z) == serial) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    false
}

/// Waits for a restarting Zune HD to be on USB again, at most 90 s.
pub(super) fn wait_until_back(serial: &str) -> Result<(), ZuneError> {
    let second = Duration::from_secs(1);
    let start = Instant::now();
    // it shows up for a moment while starting, then drops off again
    let mut steady = 0;
    while steady < 8 {
        if start.elapsed() > 90 * second {
            return Err(ZuneError::NotPlugged);
        }
        std::thread::sleep(second);
        let on = bus().iter().any(|z| serial_for(z) == serial);
        steady = if on { steady + 1 } else { 0 };
    }
    Ok(())
}

/// Every Zune plugged in now. Reads only USB descriptors: it never opens one.
pub fn list() -> Vec<Found> {
    bus()
        .iter()
        .map(|z| Found {
            serial: serial_for(z),
            model: Model::from_squirt(z.model),
        })
        .collect()
}

/// Is the Zune behind this `zune://` path plugged in?
pub fn present(path: &str) -> bool {
    serial_of(path).is_some_and(|s| list().iter().any(|f| f.serial == s))
}

/// The model of the Zune behind this path, if it is plugged in.
pub fn model(path: &str) -> Option<Model> {
    let serial = serial_of(path)?;
    list()
        .into_iter()
        .find(|f| f.serial == serial)
        .map(|f| f.model)
}

/// What went wrong talking to a Zune, worded for the user.
#[derive(Debug)]
pub enum ZuneError {
    NotPlugged,
    /// The device could not be opened (another app has it, or no access).
    Open(String),
    /// Windows: the Zune is on a driver Media Ferry can't talk through. Holds
    /// that driver's service name, empty when it has none.
    Driver(String),
    /// It answered, but not the way MTP says it should.
    Protocol(String),
    NoKeys(keys::Problem),
    /// The device turned the key file down.
    KeysRefused(String),
}

impl std::fmt::Display for ZuneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZuneError::NotPlugged => write!(f, "the Zune is not plugged in"),
            ZuneError::Open(e) if e.contains(NO_INTERFACE) => write!(
                f,
                "the computer sees the Zune but can't connect to it: unplug it and plug it back in ({e})"
            ),
            ZuneError::Open(e) => write!(f, "could not open the Zune ({e}). {}", open_hint()),
            ZuneError::Driver(d) => {
                let now = if d.is_empty() {
                    "it has no driver now".to_string()
                } else {
                    format!("its driver now is {d}")
                };
                write!(
                    f,
                    "the Zune needs the WinUSB driver on Windows ({now}). Install it with Zadig: see docs/zune.md"
                )
            }
            ZuneError::Protocol(e) => match known_cause(e) {
                Some(why) => write!(f, "{why} ({e})"),
                None => write!(f, "the Zune did not answer as expected: {e}"),
            },
            ZuneError::NoKeys(p) => write!(f, "{p}"),
            ZuneError::KeysRefused(e) => write!(f, "the Zune refused the MTPZ key file ({e})"),
        }
    }
}

impl std::error::Error for ZuneError {}

/// What a device error means, when the user can do something about it.
fn known_cause(e: &str) -> Option<&'static str> {
    let e = e.to_ascii_lowercase();
    if e.contains("response 0x200c") {
        Some("the Zune is full")
    } else if e.contains("response 0x2019") {
        Some("the Zune is busy: wait for it, or unplug it and plug it back in")
    } else if e.contains("no such device") || e.contains("disconnected") {
        Some("the Zune was unplugged")
    } else if e.contains("0xe00002ed") {
        Some("the Zune stopped answering on USB, even after a reset: unplug it and plug it back in")
    } else if e.contains("timeout waiting for read") {
        Some("the Zune stopped answering on USB: unplug it and plug it back in")
    } else {
        None
    }
}

fn open_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Quit Image Capture or Photos if either has it, then try again"
    } else if cfg!(windows) {
        "Close anything else that uses the Zune, such as another Media Ferry window, then try again"
    } else {
        "Check that a udev rule gives you access to USB 045e:063e and 045e:0710"
    }
}

/// The driver problem that keeps a Zune from being opened on Windows, from the
/// driver service bound to it. Zunes are single-interface devices, so Zadig
/// binds the whole device; `usbccgp` (composite) is left for nusb to look into.
#[cfg_attr(not(windows), allow(dead_code))]
fn driver_problem(driver: Option<&str>) -> Option<ZuneError> {
    let d = driver.unwrap_or_default();
    let usable = ["winusb", "usbccgp"]
        .iter()
        .any(|ok| d.eq_ignore_ascii_case(ok));
    (!usable).then(|| ZuneError::Driver(d.to_string()))
}

fn describe(e: &TransportError) -> String {
    match e {
        TransportError::Response(c) => format!("response {c:#06x}"),
        other => other.to_string(),
    }
}

/// An open session on one Zune. The handshake has run if keys were given.
/// Dropping it ends the trusted session and closes the MTP session.
pub struct Session {
    pub found: Found,
    pub info: DeviceInfo,
    pub storages: Vec<u32>,
    pub trusted: bool,
    /// Names this USB connection: it changes when the Zune is plugged in again
    /// (on Windows it may not, but there the unplugging is noticed).
    pub(super) connection: String,
    /// It was told to restart: there is no session left to close.
    gone: bool,
    t: Transport,
}

/// One storage on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Storage {
    pub id: u32,
    pub description: String,
    pub total: u64,
    pub free: u64,
}

impl Session {
    /// Opens the Zune with this serial. With `keys`, runs the MTPZ handshake
    /// when the device asks for it. A Zune HD left plugged in can stop
    /// answering on USB (macOS: 0xe00002ed, "not responding") until it is
    /// unplugged: then it is reset on USB, as a replug would, and opened again.
    pub fn open(serial: &str, keys: Option<&MtpzKeys>) -> Result<Self, ZuneError> {
        match Self::open_once(serial, keys) {
            Err(e) if not_answering(&e) && usb_reset(serial) => Self::open_once(serial, keys),
            other => other,
        }
    }

    fn open_once(serial: &str, keys: Option<&MtpzKeys>) -> Result<Self, ZuneError> {
        let _span = crate::trace::span("zune.session_open");
        let z = bus()
            .into_iter()
            .find(|z| serial_for(z) == serial)
            .ok_or(ZuneError::NotPlugged)?;
        let found = Found {
            serial: serial_for(&z),
            model: Model::from_squirt(z.model),
        };
        // no use trying again with the wrong driver: say so at once
        #[cfg(windows)]
        if let Some(e) = driver_problem(z.info.driver()) {
            return Err(e);
        }
        // just after another session closes, macOS (or Image Capture) can hold
        // the interface for a moment: try again a few times before giving up
        let mut tries = 0;
        let mut t = loop {
            match Transport::open(&z.info) {
                Ok(t) => break t,
                Err(_) if tries < 4 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(750));
                }
                Err(e) => return Err(ZuneError::Open(describe(&e))),
            }
        };
        // a reply the last session left behind can come first: ask again
        let mut stale = 0;
        let reply = loop {
            match t.transact(op::GET_DEVICE_INFO, &[], None) {
                Err(TransportError::TransactionMismatch { .. }) if stale < 3 => stale += 1,
                other => break other,
            }
        };
        let data = reply
            .map_err(|e| ZuneError::Protocol(format!("GetDeviceInfo: {}", describe(&e))))?
            .data
            .ok_or_else(|| ZuneError::Protocol("GetDeviceInfo sent no data".into()))?;
        let info = DeviceInfo::parse(&data)
            .map_err(|e| ZuneError::Protocol(format!("DeviceInfo: {e:?}")))?;
        t.open_session(1)
            .map_err(|e| ZuneError::Protocol(format!("OpenSession: {}", describe(&e))))?;
        let mut s = Session {
            found,
            info,
            storages: Vec::new(),
            trusted: false,
            connection: format!("{:?}", z.info.id()),
            gone: false,
            t,
        };
        // Storage is listed before the handshake, as the reference flow does.
        s.storages = s.u32_array(op::GET_STORAGE_IDS, &[])?;
        if let Some(keys) = keys {
            if s.asks_for_mtpz() {
                mtpz::authenticate(&mut s.t, keys).map_err(|e| match e {
                    MtpzError::Transport(t) => ZuneError::KeysRefused(describe(&t)),
                    other => ZuneError::KeysRefused(other.to_string()),
                })?;
                s.trusted = true;
            }
        }
        Ok(s)
    }

    /// Does the device want the MTPZ handshake before it allows writes?
    pub fn asks_for_mtpz(&self) -> bool {
        mtpz::advertises_mtpz(&self.info.vendor_extension_desc)
    }

    /// Firmware version as the device reports it (`03.30.00039.00-01620`).
    pub fn firmware(&self) -> &str {
        &self.info.device_version
    }

    pub fn storage(&mut self) -> Result<Vec<Storage>, ZuneError> {
        let ids = self.storages.clone();
        ids.into_iter().map(|id| self.storage_info(id)).collect()
    }

    fn storage_info(&mut self, id: u32) -> Result<Storage, ZuneError> {
        let d = self
            .t
            .transact(op::GET_STORAGE_INFO, &[id], None)
            .map_err(|e| ZuneError::Protocol(format!("GetStorageInfo: {}", describe(&e))))?
            .data
            .unwrap_or_default();
        parse_storage_info(id, &d)
            .ok_or_else(|| ZuneError::Protocol("StorageInfo was cut short".into()))
    }

    /// GetObjectPropList: every property of `handle` (or, with 0xFFFFFFFF, of
    /// every object of `format`), down to `depth`, grouped by object.
    pub fn prop_list(
        &mut self,
        handle: u32,
        format: u16,
        depth: u32,
    ) -> Result<HashMap<u32, HashMap<u16, AnyValue>>, ZuneError> {
        let d = self.prop_list_raw(handle, format, depth)?;
        parse_prop_list(&d)
            .ok_or_else(|| ZuneError::Protocol("ObjectPropList was cut short".into()))
    }

    /// `prop_list` as the Zune sent it: an ObjectPropList dataset.
    pub fn prop_list_raw(
        &mut self,
        handle: u32,
        format: u16,
        depth: u32,
    ) -> Result<Vec<u8>, ZuneError> {
        self.prop_list_of(handle, format, 0xFFFF_FFFF, depth)
    }

    /// GetObjectPropList for one property `code` (0xFFFFFFFF: all of them).
    /// One property of every track is a far smaller and quicker reply than all
    /// of them: a Zune HD with ~800 tracks takes longer than the transport's
    /// 10-second read timeout to send everything at once.
    pub fn prop_list_of(
        &mut self,
        handle: u32,
        format: u16,
        code: u32,
        depth: u32,
    ) -> Result<Vec<u8>, ZuneError> {
        Ok(self
            .t
            .transact(
                op::GET_OBJECT_PROP_LIST,
                &[handle, format as u32, code, 0, depth],
                None,
            )
            .map_err(|e| ZuneError::Protocol(format!("GetObjectPropList: {}", describe(&e))))?
            .data
            .unwrap_or_default())
    }

    /// The properties the device takes for objects of `format`.
    pub fn props_supported(&mut self, format: u16) -> Result<Vec<u16>, ZuneError> {
        let (_, d) = self.transact(0x9801, &[format as u32], None, &mut |_| {})?;
        let mut r = Reader::new(&d);
        r.u16_array()
            .map_err(|_| ZuneError::Protocol("ObjectPropsSupported was cut short".into()))
    }

    /// One MTP transaction, with `data` sent as the data phase when given.
    /// Returns the response parameters and any data the device sent back.
    pub(super) fn transact(
        &mut self,
        code: u16,
        params: &[u32],
        data: Option<&[u8]>,
        progress: &mut dyn FnMut(usize),
    ) -> Result<(Vec<u32>, Vec<u8>), ZuneError> {
        let r = self
            .t
            .transact_progress(code, params, data, progress)
            .map_err(|e| ZuneError::Protocol(format!("{}: {}", op_name(code), describe(&e))))?;
        Ok((r.params, r.data.unwrap_or_default()))
    }

    /// Restarts a Zune HD (0x9204) and waits until it is back, about 35 s.
    pub(super) fn restart(mut self) -> Result<(), ZuneError> {
        let _span = crate::trace::span("zune.restart");
        let serial = self.found.serial.clone();
        // it may go before it answers
        let _ = self.t.transact(RESTART, &[], None);
        self.gone = true;
        drop(self);
        let on = || bus().iter().any(|z| serial_for(z) == serial);
        let second = Duration::from_secs(1);
        let start = Instant::now();
        while on() {
            if start.elapsed() > 30 * second {
                return Err(ZuneError::Protocol("it did not restart".into()));
            }
            std::thread::sleep(second);
        }
        wait_until_back(&serial)
    }

    pub(super) fn u32_array(&mut self, code: u16, params: &[u32]) -> Result<Vec<u32>, ZuneError> {
        let d = self
            .t
            .transact(code, params, None)
            .map_err(|e| ZuneError::Protocol(format!("{code:#06x}: {}", describe(&e))))?
            .data
            .unwrap_or_default();
        let mut r = Reader::new(&d);
        let n = r
            .u32()
            .map_err(|_| ZuneError::Protocol("array was cut short".into()))?;
        (0..n)
            .map(|_| {
                r.u32()
                    .map_err(|_| ZuneError::Protocol("array was cut short".into()))
            })
            .collect()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.gone {
            return;
        }
        if self.trusted {
            let _ = self.t.transact(DISABLE_TRUSTED_FILES_OPERATIONS, &[], None);
            let _ = self.t.transact(op::END_TRUSTED_APP_SESSION, &[], None);
        }
        let _ = self.t.transact(op::CLOSE_SESSION, &[], None);
    }
}

/// An ObjectPropList dataset (MTP 1.1 5.4.3), grouped by object.
/// A readable name for the MTP operations media-ferry sends.
fn op_name(code: u16) -> String {
    match code {
        op::SEND_OBJECT_PROP_LIST => "SendObjectPropList".into(),
        op::SEND_OBJECT => "SendObject".into(),
        op::DELETE_OBJECT => "DeleteObject".into(),
        op::GET_OBJECT_PROP_VALUE => "GetObjectPropValue".into(),
        op::SET_OBJECT_PROP_VALUE => "SetObjectPropValue".into(),
        op::GET_OBJECT_PROP_LIST => "GetObjectPropList".into(),
        op::GET_OBJECT_HANDLES => "GetObjectHandles".into(),
        op::GET_OBJECT_REFERENCES => "GetObjectReferences".into(),
        op::SET_OBJECT_REFERENCES => "SetObjectReferences".into(),
        other => format!("{other:#06x}"),
    }
}

pub fn parse_prop_list(d: &[u8]) -> Option<HashMap<u32, HashMap<u16, AnyValue>>> {
    let mut r = Reader::new(d);
    let mut out: HashMap<u32, HashMap<u16, AnyValue>> = HashMap::new();
    if d.is_empty() {
        return Some(out);
    }
    for _ in 0..r.u32().ok()? {
        let handle = r.u32().ok()?;
        let code = r.u16().ok()?;
        let dt = r.u16().ok()?;
        let value = read_value(&mut r, dt).ok()?;
        out.entry(handle).or_default().insert(code, value);
    }
    Some(out)
}

/// One element of an ObjectPropList: handle, property, datatype and the
/// value's bytes as sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProp {
    pub handle: u32,
    pub code: u16,
    pub datatype: u16,
    pub value: Vec<u8>,
}

/// Bytes a scalar of this MTP datatype takes.
fn scalar_width(dt: u16) -> Option<usize> {
    Some(match dt & 0x0FFF {
        0x0001 | 0x0002 => 1,
        0x0003 | 0x0004 => 2,
        0x0005 | 0x0006 => 4,
        0x0007 | 0x0008 => 8,
        0x0009 | 0x000A => 16,
        _ => return None,
    })
}

/// An ObjectPropList dataset split into its elements, with each value's
/// bytes untouched (for recording what a Zune sent).
pub fn split_prop_list(d: &[u8]) -> Option<Vec<RawProp>> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?));
    let u32_at = |i: usize| Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?));
    if d.is_empty() {
        return Some(Vec::new());
    }
    let n = u32_at(0)?;
    let mut at = 4;
    let mut out = Vec::new();
    for _ in 0..n {
        let handle = u32_at(at)?;
        let code = u16_at(at + 4)?;
        let datatype = u16_at(at + 6)?;
        at += 8;
        let len = match datatype {
            0xFFFF => 1 + 2 * *d.get(at)? as usize,
            dt if dt & 0x4000 != 0 => 4 + u32_at(at)? as usize * scalar_width(dt)?,
            dt => scalar_width(dt)?,
        };
        out.push(RawProp {
            handle,
            code,
            datatype,
            value: d.get(at..at + len)?.to_vec(),
        });
        at += len;
    }
    (at == d.len()).then_some(out)
}

/// The ObjectPropList dataset of these elements.
pub fn join_prop_list(items: &[RawProp]) -> Vec<u8> {
    let mut out = (items.len() as u32).to_le_bytes().to_vec();
    for p in items {
        out.extend(p.handle.to_le_bytes());
        out.extend(p.code.to_le_bytes());
        out.extend(p.datatype.to_le_bytes());
        out.extend(&p.value);
    }
    out
}

/// A StorageInfo dataset (PIMA 15740 5.2.2).
fn parse_storage_info(id: u32, d: &[u8]) -> Option<Storage> {
    let mut r = Reader::new(d);
    r.u16().ok()?; // storage type
    r.u16().ok()?; // filesystem type
    r.u16().ok()?; // access
    let total = r.u64().ok()?;
    let free = r.u64().ok()?;
    r.u32().ok()?; // free space in objects
    let description = r.string().ok()?;
    Some(Storage {
        id,
        description,
        total,
        free,
    })
}

/// Serial -> when it was read, and (total, free) bytes, or `None` when the
/// device could not be read (kept for [`USAGE_FAIL_TTL`], so a Zune that will
/// not open is not opened again on every call).
type UsageCache = HashMap<String, (Instant, Option<(u64, u64)>)>;
const USAGE_FAIL_TTL: Duration = Duration::from_secs(5);
static USAGE: Mutex<Option<UsageCache>> = Mutex::new(None);

/// Total and free bytes on the Zune behind this path, summed over its
/// storage. Kept for a short while, since reading it opens the device. One
/// caller reads at a time and the others wait for its answer: a Zune that is
/// open cannot be opened again.
pub fn disk_usage(path: &str) -> Option<(u64, u64)> {
    let serial = serial_of(path)?.to_string();
    let mut cache = USAGE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, usage)) = cache.as_ref().and_then(|c| c.get(&serial)) {
        let ttl = if usage.is_some() {
            USAGE_TTL
        } else {
            USAGE_FAIL_TTL
        };
        if at.elapsed() < ttl {
            return *usage;
        }
    }
    let _span = crate::trace::span("zune.disk_usage_read");
    let usage = Session::open(&serial, None).ok().and_then(|mut s| {
        let storage = s.storage().ok()?;
        Some(
            storage
                .iter()
                .fold((0u64, 0u64), |(t, f), st| (t + st.total, f + st.free)),
        )
    });
    cache
        .get_or_insert_with(HashMap::new)
        .insert(serial, (Instant::now(), usage));
    usage
}

/// Forget the cached space so the next [`disk_usage`] asks the device.
pub fn invalidate_disk_usage(path: &str) {
    let Some(serial) = serial_of(path) else {
        return;
    };
    if let Ok(mut cache) = USAGE.lock() {
        if let Some(c) = cache.as_mut() {
            c.remove(serial);
        }
    }
}

/// What [`check`] found, for the Settings row and the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub name: &'static str,
    pub firmware: String,
    pub asks_for_mtpz: bool,
    /// The handshake ran and the device accepted it.
    pub unlocked: bool,
}

impl CheckReport {
    pub fn summary(&self) -> String {
        let fw = if self.firmware.is_empty() {
            String::new()
        } else {
            format!(" (firmware {})", self.firmware)
        };
        let state = match (self.asks_for_mtpz, self.unlocked) {
            (true, true) => "MTPZ handshake OK, ready to write",
            (true, false) => "asks for MTPZ, but no handshake ran",
            (false, _) => "does not ask for MTPZ",
        };
        format!("{}{fw}: {state}", self.name)
    }
}

/// Opens the Zune behind `path`, runs the handshake with the key file named
/// by `key_setting`, and closes it again. Writes nothing.
pub fn check(path: &str, key_setting: &str) -> Result<CheckReport, ZuneError> {
    let serial = serial_of(path).ok_or(ZuneError::NotPlugged)?;
    let keys = keys::load(key_setting).map_err(ZuneError::NoKeys)?;
    let s = Session::open(serial, Some(&keys))?;
    Ok(CheckReport {
        name: s.found.model.name(),
        firmware: s.firmware().to_string(),
        asks_for_mtpz: s.asks_for_mtpz(),
        unlocked: s.trusted,
    })
}

/// The first Zune plugged in, as a `zune://` path, for a check with no player chosen.
pub fn first_plugged() -> Option<String> {
    list().into_iter().next().map(|f| f.uri())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_round_trip() {
        let u = uri("d80293c8-e08d");
        assert_eq!(u, "zune://d80293c8-e08d");
        assert_eq!(serial_of(&u), Some("d80293c8-e08d"));
        assert_eq!(serial_of("zune://abc/Music"), Some("abc"));
        assert_eq!(serial_of("zune://"), None);
        assert_eq!(serial_of("mtp://abc"), None);
        assert!(is_zune_path(&u));
    }

    #[test]
    fn storage_info_parses() {
        // type, fs type, access, max, free, free objects, description, volume id
        let mut d = Vec::new();
        d.extend(3u16.to_le_bytes());
        d.extend(2u16.to_le_bytes());
        d.extend(0u16.to_le_bytes());
        d.extend(127_800_000_000u64.to_le_bytes());
        d.extend(87_200_000_000u64.to_le_bytes());
        d.extend(0xFFFF_FFFFu32.to_le_bytes());
        d.extend(squirt_mtp::dataset::encode_string("Storage"));
        d.extend(squirt_mtp::dataset::encode_string(""));
        let s = parse_storage_info(0x0001_0001, &d).unwrap();
        assert_eq!(s.description, "Storage");
        assert_eq!((s.total, s.free), (127_800_000_000, 87_200_000_000));
        assert!(parse_storage_info(1, &d[..10]).is_none());
    }

    #[test]
    fn check_summary_wording() {
        let r = CheckReport {
            name: "Zune",
            firmware: "03.30".into(),
            asks_for_mtpz: true,
            unlocked: true,
        };
        assert_eq!(
            r.summary(),
            "Zune (firmware 03.30): MTPZ handshake OK, ready to write"
        );
    }

    #[test]
    fn a_prop_list_splits_and_joins_back_byte_for_byte() {
        use squirt_mtp::dataset::encode_string;
        let mut d = 3u32.to_le_bytes().to_vec();
        for (h, code, dt, v) in [
            (7u32, 0xDC44u16, 0xFFFFu16, encode_string("Army of Me")),
            (7, 0xDC8B, 0x0004, 3u16.to_le_bytes().to_vec()),
            (7, 0xDC86, 0x4002, [2, 0, 0, 0, 0xAB, 0xCD].to_vec()),
        ] {
            d.extend(h.to_le_bytes());
            d.extend(code.to_le_bytes());
            d.extend(dt.to_le_bytes());
            d.extend(v);
        }
        let items = split_prop_list(&d).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[2].value, [2, 0, 0, 0, 0xAB, 0xCD]);
        assert_eq!(join_prop_list(&items), d);
        let parsed = parse_prop_list(&d).unwrap();
        assert_eq!(parsed[&7][&0xDC44], AnyValue::Str("Army of Me".into()));
        assert!(split_prop_list(&d[..d.len() - 1]).is_none(), "cut short");
    }

    #[test]
    fn a_zune_on_another_windows_driver_is_told_to_use_winusb() {
        assert!(driver_problem(Some("WinUSB")).is_none());
        assert!(driver_problem(Some("WINUSB")).is_none());
        assert!(driver_problem(Some("usbccgp")).is_none());
        // the Zune software's driver, and none at all
        let zune = driver_problem(Some("WUDFRd")).unwrap().to_string();
        assert!(zune.contains("WUDFRd") && zune.contains("Zadig"), "{zune}");
        let none = driver_problem(None).unwrap().to_string();
        assert!(
            none.contains("no driver") && none.contains("Zadig"),
            "{none}"
        );
        // a reset can't fix a driver
        assert!(!not_answering(&driver_problem(None).unwrap()));
    }

    #[test]
    fn errors_name_the_fix() {
        let e = ZuneError::NoKeys(keys::Problem::Missing("/x/.mtpz-data".into()));
        assert!(e.to_string().contains("no MTPZ key file"));
        assert!(ZuneError::Open("busy".into())
            .to_string()
            .contains("could not open the Zune"));
        let full = ZuneError::Protocol("SendObject: response 0x200c".into()).to_string();
        assert!(full.starts_with("the Zune is full"), "{full}");
        let other = ZuneError::Protocol("SendObject: response 0x2002".into()).to_string();
        assert!(other.contains("did not answer as expected"), "{other}");
    }
}

#[cfg(test)]
mod reset_tests {
    use super::*;

    #[test]
    fn a_zune_that_stopped_answering_is_reset_and_others_are_not() {
        let p = |m: &str| ZuneError::Protocol(m.into());
        assert!(not_answering(&p(
            "GetDeviceInfo: io: unknown (error 0xe00002ed)"
        )));
        assert!(not_answering(&p(
            "GetObjectPropList: io: timeout waiting for read"
        )));
        let not_set_up = ZuneError::Open("usb: interface not found".into());
        assert!(not_answering(&not_set_up));
        let said = not_set_up.to_string();
        assert!(said.contains("plug it back in"), "{said}");
        assert!(!said.contains("Image Capture"), "{said}");
        assert!(!not_answering(&p("SendObjectPropList: response 0x2002")));
        assert!(!not_answering(&ZuneError::NotPlugged));
        assert!(!not_answering(&ZuneError::Open(
            "could not open device for exclusive access".into()
        )));
        assert!(p("GetDeviceInfo: io: unknown (error 0xe00002ed)")
            .to_string()
            .contains("unplug it and plug it back in"));
    }
}
