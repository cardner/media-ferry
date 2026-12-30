//! Which saved player a Walkman on Wi-Fi is.
//!
//! musicOS gives a serial of its own, which nothing on the player's drives
//! shows. So a Walkman that was synced by cable before is only known to be the
//! same one because the user said so. Its profile, with the chosen music, then
//! counts for both ways. That matters: chosen music defines what a sync leaves
//! on the player.

use super::client::Found;
use crate::player::PlayerKind;
use crate::walkman::{DeviceProfile, SyncSettings, PENDING_DEVICE_ID};

/// The saved player that was paired as this one.
pub fn key_of(settings: &SyncSettings, serial: &str) -> Option<String> {
    let mut devices = settings.devices.iter();
    let (key, _) = devices.find(|(_, p)| p.wifi_serial == serial)?;
    Some(key.clone())
}

/// The saved players it could be: Walkmans seen by cable, of a model that does
/// not contradict, and not paired yet.
pub fn could_be(settings: &SyncSettings, model: &str) -> Vec<String> {
    let fits = |key: &str, p: &DeviceProfile| {
        key != PENDING_DEVICE_ID
            && !p.kind_has_no_wifi()
            && p.wifi_serial.is_empty()
            && !p.primary_serial().is_empty()
            && same_model(&p.model, model)
    };
    let devices = settings.devices.iter();
    devices
        .filter(|(key, p)| fits(key, p))
        .map(|(key, _)| key.clone())
        .collect()
}

/// By cable a player may give no model, or a shorter one (`NW-ZX300`).
fn same_model(cable: &str, wifi: &str) -> bool {
    let plain = |m: &str| {
        let m = m.trim().to_ascii_uppercase();
        m.strip_prefix("NW-").unwrap_or(&m).to_string()
    };
    let (cable, wifi) = (plain(cable), plain(wifi));
    cable.is_empty() || cable.starts_with(&wifi) || wifi.starts_with(&cable)
}

/// Whether to ask which saved player this is. Also for one that was paired
/// before it was first plugged in: its profile goes when it turns out to be
/// another's, and the user says whose music stays ([`has_own_music`]).
pub fn worth_asking(settings: &SyncSettings, player: &Found) -> bool {
    let alone = |key: String| settings.devices[&key].primary_serial().is_empty();
    key_of(settings, &player.serial).is_none_or(alone)
        && !could_be(settings, &player.model).is_empty()
}

/// Whether music was chosen for this Walkman over Wi-Fi, and another choice than
/// the saved player `key` has.
pub fn has_own_music(settings: &SyncSettings, serial: &str, key: &str) -> bool {
    let of_wifi = key_of(settings, serial).and_then(|k| settings.devices.get(&k));
    let of_cable = settings.devices.get(key);
    of_wifi
        .zip(of_cable)
        .is_some_and(|(wifi, cable)| wifi.chose_music() && !wifi.same_music(cable))
}

/// Gives the saved player `key` the music that was chosen over Wi-Fi. Before
/// [`remember`], which removes the profile that has it.
pub fn take_music(settings: &mut SyncSettings, serial: &str, key: &str) {
    let from = key_of(settings, serial).and_then(|k| settings.devices.get(&k).cloned());
    if let (Some(from), Some(to)) = (from, settings.devices.get_mut(key)) {
        to.selection = from.selection;
        to.podcasts = from.podcasts;
        (to.sample_gb, to.sample_seed) = (from.sample_gb, from.sample_seed);
    }
}

/// The name of a Walkman known over Wi-Fi only that has music chosen for it,
/// when the player in use may be the same one by cable and has none.
pub fn with_music_apart(settings: &SyncSettings) -> Option<String> {
    let active = settings.active_profile().filter(|p| !p.chose_music())?;
    active.wifi_serial.is_empty().then_some(())?;
    let mut devices = settings.devices.values();
    let apart = devices.find(|p| {
        !p.wifi_serial.is_empty()
            && p.primary_serial().is_empty()
            && p.chose_music()
            && could_be(settings, &p.model).contains(&settings.active_device)
    })?;
    Some(apart.name.clone())
}

/// Saves where the player is, with the saved player `same`. `None`: with the one
/// it was paired as, or a new one. Gives the key of its profile.
pub fn remember(settings: &mut SyncSettings, player: &Found, same: Option<&str>) -> String {
    let before = key_of(settings, &player.serial);
    let same = same.filter(|key| settings.devices.contains_key(*key));
    let key = match (same, &before) {
        (Some(key), _) => key.to_string(),
        (None, Some(key)) => key.clone(),
        (None, None) => format!("musicos-{}", player.serial),
    };
    if let Some(old) = before.filter(|old| *old != key) {
        settings.devices.remove(&old);
        if settings.active_device == old {
            settings.active_device.clone_from(&key);
        }
    }
    let profile = settings
        .devices
        .entry(key.clone())
        .or_insert_with(|| DeviceProfile {
            name: player.model.clone(),
            // which playlists it wants is settled when it can sync
            device_kind: PlayerKind::Stock,
            ..DeviceProfile::default()
        });
    if profile.model.is_empty() {
        profile.model.clone_from(&player.model);
    }
    profile.wifi_serial.clone_from(&player.serial);
    profile.wifi_address.clone_from(&player.address);
    if nobody_in_use(settings) {
        settings.active_device.clone_from(&key);
    }
    key
}

/// Ends the pairing with a Walkman. One that was seen by cable stays a saved
/// player, with its chosen music; of another nothing is left.
pub fn forget(settings: &mut SyncSettings, serial: &str) {
    let Some(key) = key_of(settings, serial) else {
        return;
    };
    match settings.devices.get_mut(&key) {
        Some(player) if player.is_known_by_cable() => {
            player.wifi_serial.clear();
            player.wifi_address.clear();
        }
        _ => {
            settings.devices.remove(&key);
            if settings.active_device == key {
                settings.active_device.clear();
            }
        }
    }
}

/// No player was ever in use: there is none, or only the empty profile that
/// waits for the first one.
fn nobody_in_use(settings: &SyncSettings) -> bool {
    let active = settings.active_profile();
    active.is_none_or(|p| {
        settings.active_device == PENDING_DEVICE_ID
            && p.internal_drive.is_empty()
            && p.sd_drive.is_empty()
    })
}

impl DeviceProfile {
    fn chose_music(&self) -> bool {
        !self.selection.is_default() || self.sample_gb > 0.0 || !self.podcasts.is_default()
    }

    fn same_music(&self, other: &Self) -> bool {
        self.selection == other.selection
            && self.podcasts == other.podcasts
            && (self.sample_gb, self.sample_seed) == (other.sample_gb, other.sample_seed)
    }

    /// It was plugged in at some time.
    pub fn is_known_by_cable(&self) -> bool {
        !(self.primary_serial().is_empty()
            && self.internal_drive.is_empty()
            && self.sd_drive.is_empty())
    }

    /// An iPod or a Zune: never a Walkman running musicOS.
    fn kind_has_no_wifi(&self) -> bool {
        match self.device_kind {
            PlayerKind::Ipod | PlayerKind::Zune => true,
            // "Android" only says that no other marker was found
            PlayerKind::Cinder | PlayerKind::Stock | PlayerKind::Android => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::stand_in::{Fault, StandIn};
    use super::*;
    use crate::selection::{Mode, Selection};

    fn profile(kind: PlayerKind, serial: &str, model: &str) -> DeviceProfile {
        DeviceProfile {
            name: serial.into(),
            internal_serial: serial.into(),
            device_kind: kind,
            model: model.into(),
            ..DeviceProfile::default()
        }
    }

    fn saved(profiles: &[DeviceProfile]) -> SyncSettings {
        let mut settings = SyncSettings::default();
        for p in profiles {
            let key = p.internal_serial.clone();
            settings.devices.insert(key, p.clone());
        }
        settings
    }

    fn found() -> (StandIn, Found) {
        let player = StandIn::new(Fault::None);
        let found = Found::at(&player.address).unwrap();
        (player, found)
    }

    #[test]
    fn only_a_walkman_it_can_be_is_offered() {
        let mut paired = profile(PlayerKind::Stock, "paired", "NW-ZX300A");
        paired.wifi_serial = "ffffff".into();
        let settings = saved(&[
            profile(PlayerKind::Ipod, "ipod", ""),
            profile(PlayerKind::Zune, "zune", "Zune"),
            profile(PlayerKind::Stock, "wm1a", "NW-WM1A"),
            profile(PlayerKind::Cinder, "zx300", "NW-ZX300"),
            profile(PlayerKind::Android, "nothing-told", ""),
            paired,
        ]);
        assert_eq!(could_be(&settings, "NW-ZX300A"), ["nothing-told", "zx300"]);
        assert_eq!(could_be(&settings, "NW-WM1A"), ["nothing-told", "wm1a"]);
    }

    #[test]
    fn the_same_walkman_keeps_its_music_and_its_name() {
        let mut settings = saved(&[profile(PlayerKind::Cinder, "zx300", "NW-ZX300")]);
        let chosen = Selection {
            mode: Mode::Chosen,
            ..Selection::default()
        };
        settings.devices.get_mut("zx300").unwrap().selection = chosen.clone();
        let (_player, found) = found();
        assert!(worth_asking(&settings, &found));
        assert_eq!(remember(&mut settings, &found, Some("zx300")), "zx300");
        assert_eq!(settings.devices.len(), 1);
        let p = &settings.devices["zx300"];
        assert_eq!((&*p.name, &*p.model), ("zx300", "NW-ZX300"));
        assert_eq!(p.device_kind, PlayerKind::Cinder);
        assert_eq!(p.selection, chosen);
        assert_eq!(p.wifi_serial, StandIn::SERIAL);
        assert_eq!(p.wifi_address, found.address);
        assert!(!worth_asking(&settings, &found), "it is known now");
    }

    #[test]
    fn a_new_walkman_gets_a_profile_and_a_new_address_replaces_the_old() {
        let mut settings = saved(&[profile(PlayerKind::Ipod, "ipod", "")]);
        settings.active_device = "ipod".into();
        let (_player, mut found) = found();
        assert!(!worth_asking(&settings, &found));
        let key = remember(&mut settings, &found, None);
        assert_eq!(key, format!("musicos-{}", StandIn::SERIAL));
        assert_eq!(settings.devices[&key].name, "NW-ZX300A");
        assert_eq!(settings.active_device, "ipod", "the player in use stays");
        found.address = "127.0.0.9".into();
        assert_eq!(remember(&mut settings, &found, None), key);
        assert_eq!(settings.devices.len(), 2);
        assert_eq!(settings.devices[&key].wifi_address, "127.0.0.9");
    }

    #[test]
    fn paired_first_and_plugged_in_later_becomes_one_player() {
        let mut settings = SyncSettings::default();
        let (_player, found) = found();
        let wifi = remember(&mut settings, &found, None);
        assert_eq!(settings.active_device, wifi, "there was none in use");
        let cable = profile(PlayerKind::Stock, "zx300", "NW-ZX300A");
        settings.devices.insert("zx300".into(), cable);
        assert!(worth_asking(&settings, &found));
        let own = |s: &SyncSettings| has_own_music(s, StandIn::SERIAL, "zx300");
        assert!(!own(&settings));
        // with music chosen for it, the user says whose stays
        settings.devices.get_mut(&wifi).unwrap().selection.mode = Mode::Chosen;
        assert!(worth_asking(&settings, &found) && own(&settings));
        assert_eq!(with_music_apart(&settings), None, "it is the one in use");
        settings.active_device = "zx300".into();
        assert_eq!(with_music_apart(&settings).as_deref(), Some("NW-ZX300A"));
        let mut other = settings.clone();
        assert_eq!(remember(&mut other, &found, Some("zx300")), "zx300");
        assert!(other.devices["zx300"].selection.is_default());
        take_music(&mut settings, StandIn::SERIAL, "zx300");
        assert_eq!(settings.devices["zx300"].selection.mode, Mode::Chosen);
        settings.active_device = wifi;
        assert_eq!(remember(&mut settings, &found, Some("zx300")), "zx300");
        assert_eq!(settings.devices.len(), 1);
        assert_eq!(settings.active_device, "zx300");
    }

    #[test]
    fn it_survives_a_restart_and_older_settings_stay_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.json");
        let mut settings = saved(&[profile(PlayerKind::Ipod, "ipod", "")]);
        settings.save_to(&path).unwrap();
        let text = || std::fs::read_to_string(&path).unwrap();
        assert!(!text().contains("wifi"));
        let (_player, found) = found();
        let key = remember(&mut settings, &found, None);
        settings.save_to(&path).unwrap();
        assert!(!text().contains("wmk"));
        let again = SyncSettings::load_from(&path);
        assert_eq!(key_of(&again, StandIn::SERIAL), Some(key));
    }
}
