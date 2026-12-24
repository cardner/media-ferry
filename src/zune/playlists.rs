//! Playlists on a Zune: the library's and the Navidrome ones chosen for it.
//!
//! A Zune playlist is an object (format 0xBA05) in the Playlists folder whose
//! references are its tracks, in order. A sync makes one for each
//! playlist in the plan, holding the tracks of it that are on the Zune, and
//! keeps it up to date. It deletes the ones it made that are no longer in the
//! plan. Playlists made on the Zune or by other software are left alone. The
//! ones Media Ferry made are in the catalog's `zune_playlists` table.

use std::collections::{BTreeMap, HashMap};

use super::device::{self, Session};
use super::objects::{Link, Writer};
use crate::catalog::Catalog;
use crate::storage::{self, target::Target};
use crate::sync::result::SyncResult;

/// A library playlist's name on the Zune: its file name without the extension.
pub fn title(file_name: &str) -> String {
    match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 4 => stem.to_string(),
        _ => file_name.to_string(),
    }
}

/// The playlists to have on the Zune: title → track handles, in order. A
/// track not on the Zune is left out, and so is a playlist left empty.
pub fn wanted(
    plan: &HashMap<String, Vec<String>>,
    on_zune: &HashMap<String, u32>,
) -> BTreeMap<String, Vec<u32>> {
    plan.iter()
        .map(|(name, rels)| {
            let handles: Vec<u32> = rels
                .iter()
                .filter_map(|r| on_zune.get(&storage::fold_rel(r)).copied())
                .collect();
            (title(name), handles)
        })
        .filter(|(_, h)| !h.is_empty())
        .collect()
}

/// Brings the Zune's playlists in line with `wanted`. `made` (title → handle)
/// is what Media Ferry made before; returns what it holds afterwards.
pub fn apply<L: Link>(
    w: &mut Writer<'_, L>,
    wanted: &BTreeMap<String, Vec<u32>>,
    made: &HashMap<String, u32>,
    result: &mut SyncResult,
) -> HashMap<String, u32> {
    let mut now = HashMap::new();
    let (mut written, mut failed) = (0, 0);
    for (title, tracks) in wanted {
        match w.playlist(made.get(title).copied(), title, tracks) {
            Ok(h) => {
                now.insert(title.clone(), h);
                written += 1;
            }
            Err(e) => {
                failed += 1;
                // keep the old handle, so a later sync updates rather than duplicates
                if let Some(&h) = made.get(title) {
                    now.insert(title.clone(), h);
                }
                result.log(format!("! playlist {title}: {e}"));
            }
        }
    }
    let mut removed = 0;
    for (title, &h) in made.iter().filter(|(t, _)| !wanted.contains_key(*t)) {
        match w.remove_object(h) {
            Ok(()) => removed += 1,
            Err(e) => {
                now.insert(title.clone(), h);
                result.log(format!("! playlist {title} not removed: {e}"));
            }
        }
    }
    if written + removed + failed > 0 {
        result.log(format!(
            "Zune: {written} playlist(s) written, {removed} removed{}",
            if failed > 0 {
                format!(", {failed} failed")
            } else {
                String::new()
            }
        ));
    }
    now
}

/// The sync step: the plan's playlists onto the Zune `on`. Unless
/// `all` of the chosen ones are in `plan`, none is removed.
pub fn sync(
    on: &Target,
    key_setting: &str,
    plan: &HashMap<String, Vec<String>>,
    all: bool,
    cat: &mut Catalog,
    result: &mut SyncResult,
) {
    let Some(serial) = device::serial_of(on.folder()).map(str::to_string) else {
        return;
    };
    let on_zune: HashMap<String, u32> = cat
        .zune_objects(&serial)
        .into_values()
        .map(|o| (storage::fold_rel(&o.rel), o.handle))
        .collect();
    let wanted = wanted(plan, &on_zune);
    let mut made = cat.zune_playlists(&serial);
    let mut kept = HashMap::new();
    if !all {
        (made, kept) = made
            .into_iter()
            .partition(|(title, _)| wanted.contains_key(title));
    }
    if wanted.is_empty() && made.is_empty() {
        return;
    }
    let keys = match super::keys::load(key_setting) {
        Ok(k) => k,
        Err(e) => {
            result.log(format!("Zune: playlists not written — {e}"));
            return;
        }
    };
    let mut session = match Session::open(&serial, Some(&keys)) {
        Ok(s) if !s.asks_for_mtpz() || s.trusted => s,
        Ok(_) => {
            result.log("Zune: playlists not written — the handshake did not run");
            return;
        }
        Err(e) => {
            result.log(format!("Zune: playlists not written — {e}"));
            return;
        }
    };
    let Some(&storage_id) = session.storages.first() else {
        return;
    };
    let _span = crate::trace::span("zune.write_playlists");
    let mut now = apply(
        &mut Writer::new(&mut session, storage_id),
        &wanted,
        &made,
        result,
    );
    now.extend(kept);
    if let Err(e) = cat.set_zune_playlists(&serial, &now) {
        result.log(format!("Zune: playlists not saved in the catalog: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zune::objects::fake::Fake;
    use crate::zune::objects::format;
    use crate::zune::objects::ROOT;

    fn plan(lists: &[(&str, &[&str])]) -> HashMap<String, Vec<String>> {
        lists
            .iter()
            .map(|(n, rels)| (n.to_string(), rels.iter().map(|r| r.to_string()).collect()))
            .collect()
    }

    #[test]
    fn playlists_hold_the_tracks_on_the_zune_in_order() {
        let on_zune = HashMap::from([
            (
                storage::fold_rel("AFI/Sing the Sorrow/01 Miseria Cantare.flac"),
                11,
            ),
            (
                storage::fold_rel("1876/One Time Coming/01 One Time Coming.flac"),
                12,
            ),
        ]);
        let w = wanted(
            &plan(&[
                (
                    "Road Trip.m3u8",
                    &[
                        "1876/One Time Coming/01 One Time Coming.flac",
                        "Not/On/Zune.flac",
                        "AFI/Sing the Sorrow/01 Miseria Cantare.flac",
                    ],
                ),
                ("Empty.m3u", &["Not/On/Zune.flac"]),
            ]),
            &on_zune,
        );
        assert_eq!(w, BTreeMap::from([("Road Trip".to_string(), vec![12, 11])]));
        assert_eq!(title("Mix.2024.m3u8"), "Mix.2024");
    }

    #[test]
    fn a_sync_makes_updates_remakes_and_removes_only_its_own_playlists() {
        let mut dev = Fake::default();
        let mut result = SyncResult::default();
        // someone else's playlist
        let mut w = Writer::new(&mut dev, 1);
        let theirs = w.playlist(None, "Test Playlist", &[]).unwrap();
        let first = apply(
            &mut w,
            &BTreeMap::from([("Road Trip".into(), vec![5, 6]), ("Old".into(), vec![7])]),
            &HashMap::new(),
            &mut result,
        );
        let road = first["Road Trip"];
        // next sync: Road Trip changes, Old is gone from the plan, and "Gone"
        // was deleted on the Zune
        let mut made = first.clone();
        made.insert("Gone".into(), 999);
        let second = apply(
            &mut w,
            &BTreeMap::from([
                ("Road Trip".into(), vec![6, 5, 8]),
                ("Gone".into(), vec![5]),
            ]),
            &made,
            &mut result,
        );
        drop(w);
        assert_eq!(second["Road Trip"], road, "updated in place");
        assert_ne!(second["Gone"], 999, "made again");
        assert!(!second.contains_key("Old"));
        assert!(!dev.objects.contains_key(&first["Old"]), "removed");
        assert!(dev.objects.contains_key(&theirs), "theirs left alone");
        assert_eq!(dev.objects[&road].refs, [6, 5, 8]);
        assert_eq!(dev.objects[&road].format, format::PLAYLIST);
        assert_eq!(dev.objects[&road].name(), "Road Trip.pla");
        let dir = dev.by_path("Playlists").unwrap();
        assert_eq!(dev.objects[&road].parent, dir);
        assert!(dev.objects.values().filter(|o| o.parent == ROOT).count() >= 1);
        assert!(
            result
                .logs
                .iter()
                .any(|l| l == "Zune: 2 playlist(s) written, 1 removed"),
            "{:?}",
            result.logs
        );
    }
}
