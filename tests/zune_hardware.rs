//! Checks against a real Zune. Ignored by default; run with a Zune plugged in:
//!
//! ```text
//! cargo test --test zune_hardware -- --ignored --nocapture
//! ```
//!
//! Reads the device and runs the MTPZ handshake with `~/.mtpz-data`. Writes nothing.

use media_ferry::sync::AppConfig;
use media_ferry::walkman::KIND_ZUNE;
use media_ferry::zune::device;

#[test]
#[ignore = "needs a Zune on USB"]
fn plugged_in_zunes_are_found_sized_and_unlocked() {
    let zunes = device::list();
    assert!(!zunes.is_empty(), "no Zune on USB");

    let detected: Vec<_> = AppConfig::load_without_detect()
        .detect_devices()
        .into_iter()
        .filter(|d| d.kind == KIND_ZUNE)
        .collect();
    assert_eq!(detected.len(), zunes.len(), "every Zune is listed as a player");

    for d in &detected {
        println!(
            "{} {} serial {} · {:.1} GB, {:.1} GB free",
            d.label,
            d.model,
            d.internal_serial,
            d.total as f64 / 1e9,
            d.free as f64 / 1e9
        );
        assert!(d.internal_serial.starts_with(device::SERIAL_PREFIX));
        assert!(d.label.starts_with("Zune"), "named from the device: {}", d.label);
        assert!(d.total > 0 && d.free <= d.total, "space read from the device");

        let report = device::check(&d.internal, "").expect("handshake with ~/.mtpz-data");
        println!("  {}", report.summary());
        assert!(report.unlocked || !report.asks_for_mtpz);
    }
}
