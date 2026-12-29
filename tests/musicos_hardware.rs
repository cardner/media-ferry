//! A check against a real Walkman running musicOS. Ignored by default; run with
//! the Walkman on Wi-Fi and Settings > Web & Sync Service set to LAN:
//!
//! ```text
//! MUSICOS_WALKMAN=walkman-ab12cd.local \
//!     cargo test --test musicos_hardware -- --ignored --nocapture
//! ```
//!
//! They ask only to read, and write nothing to the Walkman.

use std::time::Instant;

use media_ferry::manifest::Manifest;
use media_ferry::musicos::client::Client;
use media_ferry::musicos::{find, listing, pair, Found};
use media_ferry::storage;
use media_ferry::sync::{build_copy_jobs, confirmed, AppConfig};

/// Needs nobody to approve anything: no token is asked for or sent.
#[test]
#[ignore = "needs a Walkman running musicOS on Wi-Fi"]
fn a_real_walkman_is_found() {
    let started = Instant::now();
    let players = find::around().unwrap();
    println!("around   {players:?}, in {:.1?}", started.elapsed());
    let player = players.first().expect("none announced itself");
    // 192.0.2.1 is nobody's: as when its address has changed
    for last in [&*player.address, "", "192.0.2.1", "10.255.255.1"] {
        let started = Instant::now();
        let found = find::locate(&player.serial, last).unwrap();
        println!(
            "located  {found:?} from {last:?}, in {:.1?}",
            started.elapsed()
        );
        assert_eq!(found.serial, player.serial);
    }
}

#[test]
#[ignore = "needs a Walkman running musicOS on Wi-Fi, and someone to approve it"]
fn a_real_walkman_is_listed_whole() {
    let address = std::env::var("MUSICOS_WALKMAN").expect("MUSICOS_WALKMAN is its address");
    let found = Found::at(&address).unwrap();
    println!("found    {}, serial {}", found.model, found.serial);
    let serial = found.serial.clone();

    let request = pair::ask(&found, pair::Wish::Look).unwrap();
    println!(
        "approve  open {} and check the code {}; allow only read",
        request.page, request.code
    );
    let token = loop {
        if let Some(token) = request.look(&found).unwrap() {
            break token;
        }
        std::thread::sleep(pair::PAUSE);
    };
    let client = found.sign_in(&serial, token).unwrap();

    // a token is not left valid for 30 days when something fails
    let listed = list(&client);
    client.sign_out().unwrap();
    println!("signed out");
    listed.unwrap();
}

fn list(client: &Client) -> Result<(), String> {
    for room in client.storages().map_err(|t| t.text)? {
        let mut lists = vec![];
        for _ in 0..2 {
            let started = Instant::now();
            let files = listing::everything(client, room.storage).map_err(|t| t.text)?;
            println!(
                "listed   {}: {} files, {:.1} GB, in {:.1} s",
                room.storage.name(),
                files.len(),
                files.iter().map(|f| f.size).sum::<u64>() as f64 / 1e9,
                started.elapsed().as_secs_f64()
            );
            lists.push(files);
        }
        if lists[0] != lists[1] {
            return Err("asked a second time, it gave another list".into());
        }
    }
    Ok(())
}

/// What Preview shows for the player in use, by the settings in
/// `SONY_SYNC_ROOT`: over Wi-Fi when its cable is not plugged in. Saved in that
/// folder, to compare one way with the other.
#[test]
#[ignore = "needs a paired Walkman running musicOS on Wi-Fi"]
fn a_real_walkman_is_previewed() {
    let root = std::env::var("SONY_SYNC_ROOT").expect("SONY_SYNC_ROOT has the settings");
    let mut config = AppConfig::load_without_detect();
    let started = Instant::now();
    let preview = confirmed::preview(&mut config, 0, &mut |_, _, _| {});
    let dest = config.dest_drive();
    println!("read     {dest}, in {:.1?}", started.elapsed());
    println!("space    {:?} (total, free)", storage::disk_usage(&dest));
    println!("sync     {:?}", config.target_refusal());
    let report = &preview.report;
    let plan = report.plan.as_ref().expect(&report.blocked);
    let on_player = &report.device_scans[&dest];
    let jobs = build_copy_jobs(&config, plan, &report.device_scans);
    println!(
        "preview  {} songs there, {} files to remove, {} to copy",
        on_player.files.len(),
        report.stale_files.len(),
        jobs.len()
    );
    let mut lines: Vec<String> = report
        .stale_files
        .iter()
        .map(|r| format!("- {r}"))
        .collect();
    lines.extend(jobs.iter().map(|j| j.progress_label()));
    lines.sort();
    let way = match dest.starts_with("musicos://") {
        true => "wifi",
        false => "cable",
    };
    let save = |name: &str, lines: Vec<String>| {
        let path = std::path::Path::new(&root).join(name);
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    };
    save(&format!("preview-{way}.txt"), lines);
    let sizes = on_player.files.iter();
    let mut sizes: Vec<String> = sizes
        .map(|(rel, (size, _))| format!("{size}\t{rel}"))
        .collect();
    sizes.sort();
    save(&format!("songs-{way}.txt"), sizes);
    let record = storage::read_text(&Manifest::path_for(&dest)).unwrap_or_default();
    save(
        &format!("record-{way}.txt"),
        record.lines().map(String::from).collect(),
    );
}
