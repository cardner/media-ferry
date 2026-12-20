//! zune-probe: answers the one question that decides the Zune plan.
//!
//! For every Zune on the USB bus it reports:
//! - what the device says about itself (model, firmware, MTP vendor extensions);
//! - whether it asks for MTPZ (`microsoft.com/MTPZ`) and offers the handshake operations;
//! - with `--write-test`, whether a write is refused before the handshake;
//! - with a key file, whether the handshake succeeds, and (with `--write-test`)
//!   whether writes then work.
//!
//! The write test creates one empty folder, `media-ferry-probe`, at the root of
//! the first storage and deletes it straight away. Nothing else is written.
//!
//! Keys are read only from `--keys PATH` or `~/.mtpz-data`. They are never printed.

use squirt_mtp::container::op;
use squirt_mtp::dataset::{self, DeviceInfo, Reader};
use squirt_mtp::device::{encode_prop_list, format, prop, PropValue, ROOT};
use squirt_mtp::devices::{find_zunes, FoundZune};
use squirt_mtp::mtpz::{self, MtpzKeys};
use squirt_mtp::transport::{Transport, TransportError};
use std::path::PathBuf;
use std::process::ExitCode;

const PROBE_FOLDER: &str = "media-ferry-probe";
const SEND_OBJECT_INFO: u16 = 0x100C;
const HANDSHAKE_OPS: [(u16, &str); 5] = [
    (0x9212, "SendWMDRMPDAppRequest"),
    (0x9213, "GetWMDRMPDAppResponse"),
    (0x9214, "EnableTrustedFilesOperations"),
    (0x9215, "DisableTrustedFilesOperations"),
    (0x9216, "EndTrustedAppSession"),
];

struct Args {
    keys: Option<PathBuf>,
    no_keys: bool,
    write_test: bool,
}

fn usage() -> ! {
    eprintln!(
        "usage: zune-probe [--keys PATH | --no-keys] [--write-test]\n\n\
         --keys PATH   MTPZ key file (default: ~/.mtpz-data)\n\
         --no-keys     skip the handshake even if ~/.mtpz-data exists\n\
         --write-test  create and delete one empty folder ({PROBE_FOLDER}) before and after the handshake"
    );
    std::process::exit(2)
}

fn parse_args() -> Args {
    let mut a = Args { keys: None, no_keys: false, write_test: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--keys" => a.keys = Some(it.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--no-keys" => a.no_keys = true,
            "--write-test" => a.write_test = true,
            _ => usage(),
        }
    }
    a
}

/// Loads keys from an explicit path or `~/.mtpz-data`. Never uses keys built into squirt-mtp.
fn load_keys(a: &Args) -> Result<Option<MtpzKeys>, String> {
    if a.no_keys {
        return Ok(None);
    }
    let path = match &a.keys {
        Some(p) => p.clone(),
        None => match MtpzKeys::default_path() {
            Some(p) if p.exists() => p,
            _ => return Ok(None),
        },
    };
    MtpzKeys::load(&path).map(Some).map_err(|e| e.to_string())
}

fn response_name(code: u16) -> &'static str {
    match code {
        0x2001 => "OK",
        0x2002 => "GeneralError",
        0x2005 => "OperationNotSupported",
        0x2008 => "InvalidStorageID",
        0x2009 => "InvalidObjectHandle",
        0x200C => "StoreFull",
        0x200D => "ObjectWriteProtected",
        0x200E => "StoreReadOnly",
        0x200F => "AccessDenied",
        0x2019 => "DeviceBusy",
        0x201D => "InvalidParameter",
        0x2020 => "SpecificationOfDestinationUnsupported",
        0xA801 => "InvalidObjectPropCode",
        _ => "?",
    }
}

fn describe(e: &TransportError) -> String {
    match e {
        TransportError::Response(c) => format!("{c:#06x} {}", response_name(*c)),
        other => other.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Write {
    Allowed,
    Refused(u16),
    Failed,
    Skipped,
}

impl std::fmt::Display for Write {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Write::Allowed => write!(f, "allowed"),
            Write::Refused(c) => write!(f, "refused ({c:#06x} {})", response_name(*c)),
            Write::Failed => write!(f, "failed (not a response code; see above)"),
            Write::Skipped => write!(f, "not tried"),
        }
    }
}

/// Creates the probe folder, then deletes it. Uses SendObjectPropList where the
/// device offers it (Zune HD), otherwise SendObjectInfo.
fn write_test(t: &mut Transport, info: &DeviceInfo, storage: u32, label: &str) -> Write {
    let created = if info.supports(op::SEND_OBJECT_PROP_LIST) {
        t.transact(
            op::SEND_OBJECT_PROP_LIST,
            &[storage, ROOT, format::ASSOCIATION as u32, 0, 0],
            Some(&encode_prop_list(0, &[(prop::OBJECT_FILE_NAME, PropValue::Str(PROBE_FOLDER.into()))])),
        )
    } else {
        t.transact(SEND_OBJECT_INFO, &[storage, ROOT], Some(&folder_object_info(storage)))
    };
    match created {
        Ok(reply) => {
            let Some(&handle) = reply.params.get(2) else {
                println!("  write test {label}: created, but the device returned no handle; delete {PROBE_FOLDER} by hand");
                return Write::Allowed;
            };
            match t.transact(op::DELETE_OBJECT, &[handle, 0], None) {
                Ok(_) => println!("  write test {label}: created and deleted {PROBE_FOLDER}"),
                Err(e) => println!("  write test {label}: created {PROBE_FOLDER} but could not delete it ({}); delete it by hand", describe(&e)),
            }
            Write::Allowed
        }
        Err(TransportError::Response(c)) => {
            println!("  write test {label}: refused, {c:#06x} {}", response_name(c));
            Write::Refused(c)
        }
        Err(e) => {
            println!("  write test {label}: failed: {}", describe(&e));
            Write::Failed
        }
    }
}

/// An ObjectInfo dataset (PIMA 15740 5.5.2) for a generic folder.
fn folder_object_info(storage: u32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(storage.to_le_bytes());
    b.extend(format::ASSOCIATION.to_le_bytes());
    b.extend(0u16.to_le_bytes()); // protection status
    b.extend(0u32.to_le_bytes()); // compressed size
    b.extend(0u16.to_le_bytes()); // thumb format
    for _ in 0..6 {
        b.extend(0u32.to_le_bytes()); // thumb size, thumb w/h, image w/h, bit depth
    }
    b.extend(ROOT.to_le_bytes()); // parent
    b.extend(1u16.to_le_bytes()); // association type: generic folder
    b.extend(0u32.to_le_bytes()); // association desc
    b.extend(0u32.to_le_bytes()); // sequence number
    b.extend(dataset::encode_string(PROBE_FOLDER));
    b.extend(dataset::encode_string("")); // date created
    b.extend(dataset::encode_string("")); // date modified
    b.extend(dataset::encode_string("")); // keywords
    b
}

fn u32_array(t: &mut Transport, code: u16, params: &[u32]) -> Result<Vec<u32>, String> {
    let d = t.transact(code, params, None).map_err(|e| describe(&e))?.data.unwrap_or_default();
    let mut r = Reader::new(&d);
    let n = r.u32().map_err(|e| format!("{e:?}"))?;
    (0..n).map(|_| r.u32().map_err(|e| format!("{e:?}"))).collect()
}

fn print_storage(t: &mut Transport, id: u32) {
    let parsed = t.transact(op::GET_STORAGE_INFO, &[id], None).map_err(|e| describe(&e)).and_then(|reply| {
        let d = reply.data.unwrap_or_default();
        let mut r = Reader::new(&d);
        let fields = (|| {
            let (_ty, _fs, access) = (r.u16()?, r.u16()?, r.u16()?);
            let (max, free) = (r.u64()?, r.u64()?);
            r.u32()?;
            Ok::<_, dataset::Truncated>((access, max, free, r.string()?))
        })();
        fields.map_err(|e| format!("{e:?}"))
    });
    match parsed {
        Ok((access, max, free, desc)) => println!(
            "  storage {id:#010x}: \"{desc}\", {:.1} GB, {:.1} GB free, access {access}",
            max as f64 / 1e9,
            free as f64 / 1e9
        ),
        Err(e) => println!("  storage {id:#010x}: info unavailable ({e})"),
    }
}

struct Outcome {
    name: String,
    asks_mtpz: bool,
    before: Write,
    handshake: Option<Result<(), String>>,
    after: Write,
}

fn probe(z: &FoundZune, keys: Option<&MtpzKeys>, do_write: bool) -> Result<Outcome, String> {
    let info = z.info.clone();
    println!(
        "\n== {} (USB {:04x}:{:04x}, serial {})",
        z.model.name(),
        info.vendor_id(),
        info.product_id(),
        z.serial.as_deref().unwrap_or("?")
    );
    let mut t = Transport::open(&info).map_err(|e| format!("could not open the device: {}", describe(&e)))?;
    let di = t
        .transact(op::GET_DEVICE_INFO, &[], None)
        .map_err(|e| format!("GetDeviceInfo: {}", describe(&e)))?
        .data
        .ok_or("GetDeviceInfo sent no data")?;
    let di = DeviceInfo::parse(&di).map_err(|e| format!("DeviceInfo: {e:?}"))?;
    println!("  device: {} {} firmware {}", di.manufacturer, di.model, di.device_version);
    println!("  vendor extensions: {}", if di.vendor_extension_desc.is_empty() { "(none)" } else { &di.vendor_extension_desc });
    let asks_mtpz = mtpz::advertises_mtpz(&di.vendor_extension_desc);
    println!("  asks for MTPZ: {}", if asks_mtpz { "yes" } else { "no" });
    let missing: Vec<&str> = HANDSHAKE_OPS.iter().filter(|(c, _)| !di.supports(*c)).map(|(_, n)| *n).collect();
    if missing.is_empty() {
        println!("  handshake operations: all 5 offered");
    } else {
        println!("  handshake operations missing: {}", missing.join(", "));
    }
    println!(
        "  object upload: SendObjectPropList {}, SendObjectInfo {}",
        if di.supports(op::SEND_OBJECT_PROP_LIST) { "yes" } else { "no" },
        if di.supports(SEND_OBJECT_INFO) { "yes" } else { "no" }
    );

    t.open_session(1).map_err(|e| format!("OpenSession: {}", describe(&e)))?;
    let storages = u32_array(&mut t, op::GET_STORAGE_IDS, &[]).map_err(|e| format!("GetStorageIDs: {e}"))?;
    for &s in &storages {
        print_storage(&mut t, s);
    }
    let storage = storages.first().copied();

    let before = match (do_write, storage) {
        (true, Some(s)) => write_test(&mut t, &di, s, "before handshake"),
        _ => Write::Skipped,
    };

    let handshake = keys.map(|k| match mtpz::authenticate(&mut t, k) {
        Ok(_) => {
            println!("  handshake: OK");
            Ok(())
        }
        Err(e) => {
            println!("  handshake: FAILED: {e}");
            Err(e.to_string())
        }
    });
    if keys.is_none() {
        println!("  handshake: not tried (no key file)");
    }

    let after = match (do_write, storage, &handshake) {
        (true, Some(s), Some(Ok(()))) => write_test(&mut t, &di, s, "after handshake"),
        _ => Write::Skipped,
    };

    if handshake.as_ref().is_some_and(|h| h.is_ok()) {
        let _ = t.transact(0x9215, &[], None); // DisableTrustedFilesOperations
        let _ = t.transact(op::END_TRUSTED_APP_SESSION, &[], None);
    }
    let _ = t.transact(op::CLOSE_SESSION, &[], None);

    Ok(Outcome { name: format!("{} ({})", z.model.name(), di.model), asks_mtpz, before, handshake, after })
}

fn verdict(o: &Outcome) -> String {
    match (&o.handshake, o.before, o.after) {
        (Some(Ok(())), Write::Refused(_), Write::Allowed) => "needs MTPZ, and the handshake unlocks writes".into(),
        (Some(Ok(())), Write::Allowed, Write::Allowed) => "writes work with or without the handshake".into(),
        (Some(Ok(())), _, Write::Skipped) => "handshake works (run with --write-test to prove it unlocks writes)".into(),
        (Some(Ok(())), _, w) => format!("handshake accepted, but writes still {w}"),
        (Some(Err(e)), _, _) => format!("handshake failed: {e}"),
        (None, Write::Allowed, _) => "writes work without MTPZ".into(),
        (None, Write::Refused(_), _) => "writes refused without MTPZ; rerun with a key file".into(),
        (None, _, _) if o.asks_mtpz => "asks for MTPZ; rerun with a key file and --write-test".into(),
        (None, _, _) => "does not ask for MTPZ; rerun with --write-test to check writes".into(),
    }
}

fn main() -> ExitCode {
    let args = parse_args();
    let keys = match load_keys(&args) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("key file: {e}");
            return ExitCode::from(2);
        }
    };
    println!("key file: {}", if keys.is_some() { "loaded" } else { "none (handshake will be skipped)" });

    let zunes = match find_zunes() {
        Ok(z) => z,
        Err(e) => {
            eprintln!("could not list USB devices: {e}");
            return ExitCode::FAILURE;
        }
    };
    if zunes.is_empty() {
        println!("no Zune found (looked for USB 045e:063e and 045e:0710)");
        return ExitCode::FAILURE;
    }

    let mut results = Vec::new();
    for z in &zunes {
        match probe(z, keys.as_ref(), args.write_test) {
            Ok(o) => results.push((o.name.clone(), verdict(&o))),
            Err(e) => {
                println!("  error: {e}");
                results.push((z.model.name().to_string(), format!("probe failed: {e}")));
            }
        }
    }

    println!("\n== summary");
    for (name, v) in &results {
        println!("  {name}: {v}");
    }
    ExitCode::SUCCESS
}
