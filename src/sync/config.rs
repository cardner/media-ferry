//! The settings, the accounts and the players found, as every task reads them.

use crate::credentials::Credentials;
use crate::library::Library;
use crate::manifest::Manifest;
use crate::musicos::client::Kind;
use crate::musicos::player::{self as wifi, CableSerials};
use crate::musicos::{saved, Token};
use crate::player::PlayerKind;
use crate::storage::target::{Guard, Target};
use crate::storage::{self, volume};
use crate::walkman::{self, DetectedDevice, OverWifi, SyncSettings};

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub settings: SyncSettings,
    /// ListenBrainz + AudioMuse accounts, saved per computer user (Settings).
    pub credentials: Credentials,
    pub new_walkman: String,
    /// Players found by the last detection (Devices screen).
    pub detected: Vec<DetectedDevice>,
}

impl AppConfig {
    pub fn load() -> Self {
        let mut cfg = Self::load_without_detect();
        cfg.refresh_drives();
        cfg
    }

    /// Read settings and `.env` without touching USB/ADB. The TUI uses this so the
    /// first frame can paint before drive detection and the library walk.
    pub fn load_without_detect() -> Self {
        crate::credentials::load_dotenv();
        let settings = SyncSettings::load();
        Self {
            settings,
            credentials: Credentials::load(),
            new_walkman: String::new(),
            detected: Vec::new(),
        }
    }

    pub fn source_dir(&self) -> String {
        walkman::resolve_library_path(&self.settings.source_dir)
    }
    /// The music library: the music folder, and any more there are.
    pub fn library(&self) -> Library {
        let more = self.settings.extra_source_dirs.iter();
        let more = more.map(|d| walkman::resolve_library_path(d));
        Library::new(std::iter::once(self.source_dir()).chain(more))
    }
    pub fn playlist_dir(&self) -> String {
        walkman::resolve_library_path(&self.settings.playlist_dir)
    }
    pub fn internal_drive(&self) -> String {
        self.settings.internal_drive()
    }
    pub fn sd_drive(&self) -> String {
        self.settings.sd_drive()
    }
    pub fn dest_drive(&self) -> String {
        // it says so without asking the player
        if let Some(route) = self.settings.wifi_route() {
            return route.dest(&self.settings.dest());
        }
        walkman::pick_dest(
            &self.settings.dest(),
            &self.internal_drive(),
            &self.sd_drive(),
        )
    }
    /// What this player's folders are checked against before a write.
    pub fn guard(&self) -> Guard {
        self.guard_for(self.settings.active_profile())
    }
    fn guard_for(&self, profile: Option<&walkman::DeviceProfile>) -> Guard {
        Guard {
            library: [self.library().folders(), &[self.playlist_dir()]].concat(),
            allow_same_volume: profile.is_some_and(|p| p.allow_same_volume),
        }
    }
    /// The folder music goes to, or why nothing may be written there. Every
    /// step that changes the player asks again, just before.
    pub fn checked_target(&self) -> Result<Target, String> {
        let dest = self.dest_drive();
        if dest.is_empty() {
            // paths on it would be ones in the folder the app was started from
            return Err(self.no_target());
        }
        self.guard().check_sync(&dest)
    }
    /// The same for another folder on the player, and for what is no sync. Not
    /// over Wi-Fi.
    pub fn checked(&self, folder: &str) -> Result<Target, String> {
        self.guard().check(folder)
    }
    /// Why a sync would write nothing; `None` when it may.
    pub fn target_refusal(&self) -> Option<String> {
        self.checked_target().err()
    }
    /// What to do about a player without a folder to sync to.
    fn no_target(&self) -> String {
        if let Some(why) = self.settings.wifi_trouble() {
            return format!("This Walkman is not plugged in, and not reached over Wi-Fi: {why}.");
        }
        if self.dest_choice() == walkman::DEST_SD {
            "Music goes to this player's SD card, and none was found. Put the card in, or change Settings > Player > Copy music to.".into()
        } else {
            "No player to sync to was found. Plug it in, or set Settings > Player > Music folder on it.".into()
        }
    }
    /// Why `path` is no folder of a player, for what only reads it.
    pub fn refusal_for(&self, path: &str) -> Option<String> {
        self.guard().refusal(path).map(|r| r.to_string())
    }
    /// Where a sync writes, in full: `/Volumes/WALKMAN/MUSIC on volume WALKMAN`.
    pub fn target_line(&self) -> String {
        let dest = self.dest_drive();
        match storage::label(&dest) {
            _ if dest.is_empty() => "no player".into(),
            label if self.settings.wifi_route().is_some() => label,
            label if label.is_empty() => dest,
            label => format!("{dest} on volume {label}"),
        }
    }
    /// No sync has written there yet, as far as its files tell.
    pub fn target_is_new(&self) -> bool {
        let dest = self.dest_drive();
        !dest.is_empty()
            && matches!(
                storage::scheme(&dest),
                storage::Scheme::Fs | storage::Scheme::Adb | storage::Scheme::MusicOs
            )
            && !storage::exists(&Manifest::path_for(&dest))
    }
    pub fn other_drive(&self) -> String {
        let dest = self.dest_drive();
        if storage::fold_path(&dest) == storage::fold_path(&self.internal_drive()) {
            self.sd_drive()
        } else {
            self.internal_drive()
        }
    }
    pub fn kind(&self) -> PlayerKind {
        self.settings.device_kind()
    }
    pub fn is_android(&self) -> bool {
        self.kind() == PlayerKind::Android
    }
    pub fn is_cinder(&self) -> bool {
        self.kind() == PlayerKind::Cinder
    }
    pub fn is_stock(&self) -> bool {
        self.kind() == PlayerKind::Stock
    }
    pub fn is_ipod(&self) -> bool {
        self.kind() == PlayerKind::Ipod
    }
    /// Zune: lossless music goes on as WMA Lossless (else AAC 256k).
    pub fn zune_lossless(&self) -> bool {
        self.is_zune()
            && self
                .settings
                .active_profile()
                .is_some_and(|p| p.zune_lossless)
    }
    /// Zune: how its music is converted.
    pub fn zune_setup(&self) -> crate::zune::convert::Setup {
        crate::zune::convert::Setup {
            ffmpeg: self.settings.zune_ffmpeg.clone(),
            lossless: self.zune_lossless(),
            keep: self.settings.zune_keep(),
        }
    }
    pub fn is_zune(&self) -> bool {
        self.kind() == PlayerKind::Zune
    }
    /// The active iPod's firmware sub-type (None when it is not an iPod).
    pub fn ipod_firmware(&self) -> Option<crate::ipod::Firmware> {
        self.settings.ipod_firmware()
    }
    /// iPod whose music goes under short `Fnn/NAME` paths (in `iPod_Control`).
    pub fn ipod_short_names(&self) -> bool {
        self.is_ipod() && crate::ipod::uses_short_names(&self.internal_drive())
    }
    pub fn dest_is_connected(&self) -> bool {
        let d = self.dest_drive();
        !d.is_empty() && storage::isdir(&d)
    }
    pub fn dest_is_internal(&self) -> bool {
        storage::fold_path(&self.dest_drive()) == storage::fold_path(&self.internal_drive())
    }
    pub fn device_name(&self) -> String {
        self.settings.device_name()
    }
    pub fn persist(&self) -> std::io::Result<()> {
        self.settings.save()
    }

    pub fn dest_choice(&self) -> String {
        self.settings.dest()
    }
    pub fn set_dest(&mut self, dest: &str) {
        self.settings.active_profile_mut().dest = dest.to_string();
    }
    pub fn set_device_kind(&mut self, kind: PlayerKind) {
        self.settings.active_profile_mut().device_kind = kind;
    }
    pub fn set_device_name(&mut self, name: &str) {
        self.settings.active_profile_mut().name = name.to_string();
    }
    pub fn set_internal_drive(&mut self, path: &str) {
        self.settings.active_profile_mut().internal_drive = path.to_string();
        self.settings.auto_detect_drives = false;
    }
    pub fn set_sd_drive(&mut self, path: &str) {
        self.settings.active_profile_mut().sd_drive = path.to_string();
        self.settings.auto_detect_drives = false;
    }
    pub fn set_internal_max_gb(&mut self, value: f64) {
        self.settings.active_profile_mut().internal_max_gb = value;
    }
    pub fn set_sd_max_gb(&mut self, value: f64) {
        self.settings.active_profile_mut().sd_max_gb = value;
    }
    /// First run only: copy a Walkman's `listen_sources.conf` into the computer's
    /// credentials file. After that the device is never read for credentials.
    pub fn import_device_credentials(&mut self) {
        if crate::credentials::import_first_run(&self.internal_drive(), &self.sd_drive()) {
            self.credentials = Credentials::load();
        }
    }

    /// Every player plugged in now. One marked volume (or none) is found the
    /// same way as before multi-device support; two or more are listed each.
    pub fn detect_devices(&self) -> Vec<DetectedDevice> {
        let _look = volume::OneLook::start();
        self.look_for_devices().0
    }

    /// [`Self::detect_devices`], and the volumes that may be the SD card.
    fn look_for_devices(&self) -> (Vec<DetectedDevice>, Vec<String>) {
        #[cfg(test)]
        if let Some(found) = PLUGGED_IN.with_borrow(Clone::clone) {
            return (found, Vec::new());
        }
        let volumes = walkman::without_refused(walkman::mounted_volumes(), &self.guard());
        let (mut found, unsure) = self.detect_volume_devices(&volumes);
        found.extend(detect_zunes());
        (found, unsure)
    }

    fn detect_volume_devices(
        &self,
        volumes: &[walkman::VolumeCandidate],
    ) -> (Vec<DetectedDevice>, Vec<String>) {
        if walkman::marked_volumes(volumes) >= 2 {
            let found = walkman::detect_marked_devices(volumes, &self.settings);
            return (found, Vec::new());
        }
        // An iPod keeps its music in `Music/`, like an Android Walkman.
        let android = self.is_android() || self.is_ipod();
        let look = |android| {
            let found = walkman::detect_walkman_paths(volumes, &self.settings, android);
            ((found.internal, found.sd), found.unsure)
        };
        let (mut paths, unsure) = look(android);
        if paths.0.is_empty() && paths.1.is_empty() {
            paths = storage::detect_android_mounts();
        }
        if android
            && walkman::infer_device_kind(&paths.0, &paths.1) == PlayerKind::Cinder
            && !storage::is_remote(&paths.0)
            && !storage::is_remote(&paths.1)
        {
            let (cinder_paths, _) = look(false);
            if !cinder_paths.0.is_empty() || !cinder_paths.1.is_empty() {
                paths = cinder_paths;
            }
        }
        if paths.0.is_empty() && paths.1.is_empty() {
            return (Vec::new(), unsure);
        }
        let kind = walkman::infer_device_kind(&paths.0, &paths.1);
        (vec![DetectedDevice::new(&paths.0, &paths.1, kind)], unsure)
    }

    /// Re-detect players and bind one: the active player if it is plugged in or
    /// answers over Wi-Fi, otherwise the first one found.
    pub fn refresh_drives(&mut self) -> bool {
        self.refresh(true)
    }

    /// Looks for the active player only: another one that is plugged in is not
    /// used in its place. For what the user said yes to for this one.
    pub fn refresh_active(&mut self) -> bool {
        self.refresh(false)
    }

    fn refresh(&mut self, or_another: bool) -> bool {
        if !self.settings.auto_detect_drives {
            let dropped = self.drop_refused_drives();
            if dropped {
                let _ = self.persist();
            }
            let saved = self.settings.active_profile();
            let plugged_in = saved.is_some_and(|p| {
                [&p.internal_drive, &p.sd_drive]
                    .map(|d| storage::isdir(d))
                    .contains(&true)
            });
            self.look_on_wifi(plugged_in);
            return dropped;
        }
        let _look = volume::OneLook::start();
        let (detected, unsure) = self.look_for_devices();
        self.detected = detected;
        self.settings.notices.clear();
        if !unsure.is_empty() {
            self.settings.notices.push(format!(
                "Any of these could be the SD card, so none is used: {}. Type the right one in Settings > Player > Music folder on its SD card",
                unsure.join(", ")
            ));
        }
        let dropped = self.drop_refused_drives();
        let active = self.settings.active_profile().cloned();
        let is_active = |d: &&DetectedDevice| {
            let active = active.as_ref();
            active.is_some_and(|p| p.matches(&d.internal_serial, &d.sd_serial))
        };
        let plugged_in = self.detected.iter().find(is_active).cloned();
        if self.look_on_wifi(plugged_in.is_some()) {
            if dropped {
                let _ = self.persist();
            }
            return dropped;
        }
        let another = self.detected.first().filter(|_| or_another);
        match plugged_in.or_else(|| another.cloned()) {
            Some(device) => self.bind(&device) || dropped,
            None => {
                if dropped {
                    let _ = self.persist();
                }
                dropped
            }
        }
    }

    /// Connects to the active player over Wi-Fi, if it was paired and is not
    /// plugged in: the cable is faster, and can do everything. True when it is
    /// there. Can take seconds, and may have to ask the user for the token.
    pub(super) fn look_on_wifi(&mut self, plugged_in: bool) -> bool {
        self.settings.over_wifi = OverWifi::Unasked;
        let Some(player) = self.settings.active_profile() else {
            return false;
        };
        let serial = player.wifi_serial.clone();
        if serial.is_empty() {
            return false;
        }
        if plugged_in {
            wifi::forget(&serial);
            return false;
        }
        let cable = CableSerials {
            internal: player.internal_serial.clone(),
            sd: player.sd_serial.clone(),
        };
        const PAIR: &str = "press d and choose it to pair again";
        let found = match self.credentials.walkman_token(&serial) {
            Ok(Some(token)) => {
                wifi::connect(&serial, &player.wifi_address, Token::new(token), cable).map_err(
                    |t| match t.kind {
                        Kind::SignedOut => format!("it no longer lets the app in; {PAIR}"),
                        _ => t.to_string(),
                    },
                )
            }
            Ok(None) => Err(format!("its approval is not saved here; {PAIR}")),
            Err(why) => Err(format!("its approval cannot be read: {why}")),
        };
        match found {
            // it answers in USB storage mode too, with nothing to put music on
            Ok((route, _)) if route.sd.is_none() && route.internal.is_none() => {
                let why = "its storage is not available there, perhaps as USB storage is on";
                // then that is said by what was found on USB
                if self.detected.is_empty() {
                    let said = format!("Walkman on Wi-Fi: {why}");
                    self.settings.notices.push(said);
                }
                let why = why.into();
                self.settings.over_wifi = OverWifi::Away { serial, why };
                false
            }
            Ok((route, address)) => {
                self.settings.over_wifi = OverWifi::Here(route);
                let player = self.settings.active_profile_mut();
                if player.wifi_address != address {
                    player.wifi_address = address;
                    let _ = self.persist();
                }
                true
            }
            Err(why) => {
                let said = format!("Walkman not plugged in, nor reached over Wi-Fi: {why}");
                self.settings.notices.push(said);
                self.settings.over_wifi = OverWifi::Away { serial, why };
                false
            }
        }
    }

    /// Forgets saved player folders that can never be right, such as one in
    /// the library, and says so in `settings.notices`. A folder of a player
    /// plugged in now stays: it is found there each time, and the sync says
    /// why it will not write to it.
    fn drop_refused_drives(&mut self) -> bool {
        let mut dropped = false;
        for (key, profile) in self.settings.devices.clone() {
            let guard = self.guard_for(Some(&profile));
            let refused = |path: &str| {
                let found = |d: &DetectedDevice| d.internal == path || d.sd == path;
                guard
                    .refusal(path)
                    .filter(|r| r.is_final() && !self.detected.iter().any(found))
            };
            let internal = refused(&profile.internal_drive);
            let sd = refused(&profile.sd_drive);
            let Some(saved) = self.settings.devices.get_mut(&key) else {
                continue;
            };
            for why in [&internal, &sd].into_iter().flatten() {
                dropped = true;
                self.settings.notices.push(format!(
                    "Saved folder of {} forgotten. {why}",
                    if profile.name.is_empty() {
                        &key
                    } else {
                        &profile.name
                    }
                ));
            }
            if internal.is_some() {
                saved.internal_drive.clear();
            }
            if sd.is_some() {
                saved.sd_drive.clear();
                // else the share would be known as this player's card
                saved.sd_serial.clear();
            }
        }
        dropped
    }

    /// Make `device` the active player (the Devices screen calls this).
    pub fn select_device(&mut self, device: &DetectedDevice) -> bool {
        self.bind(device)
    }

    /// Make a saved, unplugged player active so its settings can be edited.
    pub fn select_saved(&mut self, key: &str) -> bool {
        if !self.settings.devices.contains_key(key) {
            return false;
        }
        self.settings.active_device = key.to_string();
        let _ = self.persist();
        true
    }

    fn bind(&mut self, device: &DetectedDevice) -> bool {
        let (created, changed) = walkman::bind_live_device(
            &mut self.settings,
            &device.internal,
            &device.sd,
            device.kind,
        );
        if created {
            self.new_walkman = self.device_name();
        }
        let bound = self.settings.active_profile().filter(|p| {
            (&p.internal_drive, &p.sd_drive) == (&device.internal, &device.sd)
                && p.matches(&device.internal_serial, &device.sd_serial)
        });
        if let Some(player) = bound {
            // plugged in, it is used by its cable
            if !player.wifi_serial.is_empty() {
                wifi::forget(&player.wifi_serial);
            }
            self.settings.over_wifi = OverWifi::Unasked;
        }
        if let Some(name) = saved::with_music_apart(&self.settings) {
            self.settings.notices.push(format!(
                "Is this the {name} you chose music for over Wi-Fi? Press d, then w, to give it that music"
            ));
        }
        self.import_device_credentials();
        let _ = self.persist();
        created || changed
    }

    pub fn dest_budget_bytes(&self, held: u64) -> u64 {
        self.budget_bytes(self.dest_is_internal(), held, || {
            Some(storage::disk_usage(&self.dest_drive())?.1)
        })
    }

    /// How much music may be on the drive: the player's own limit, or what is
    /// free with the `held` bytes a sync may replace. 0 when neither is known.
    /// `free` is asked only without a limit, as that can mean opening a Zune.
    pub fn budget_bytes(
        &self,
        internal: bool,
        held: u64,
        free: impl FnOnce() -> Option<u64>,
    ) -> u64 {
        let limit = self
            .settings
            .active_profile()
            .map_or(0.0, |p| match internal {
                true => p.internal_max_gb,
                false => p.sd_max_gb,
            });
        if limit > 0.0 {
            return (limit * 1024.0 * 1024.0 * 1024.0) as u64;
        }
        free().map_or(0, |free| walkman::budget_from_free(free, held))
    }

    /// Size of the random album sample, in bytes (0 = whole library).
    pub fn sample_bytes(&self) -> u64 {
        let gb = self
            .settings
            .active_profile()
            .map(|p| p.sample_gb)
            .unwrap_or(0.0);
        if gb > 0.0 {
            (gb * 1024.0 * 1024.0 * 1024.0) as u64
        } else {
            0
        }
    }
    /// Seed of the sample: the profile's, else one derived from the player id,
    /// so every sync of this player picks the same albums.
    pub fn sample_seed(&self) -> u64 {
        match self.settings.active_profile().map(|p| p.sample_seed) {
            Some(seed) if seed != 0 => seed,
            _ => fnv64(0, self.settings.active_device.as_bytes()),
        }
    }
    /// Where a library file goes on the player, relative to its music folder:
    /// an iPod stores it under a short `Fnn/NAME` path.
    pub fn device_rel(&self, rel: &str) -> String {
        if self.ipod_short_names() {
            crate::ipod::short_path(rel)
        } else {
            rel.to_string()
        }
    }
    pub fn keep_existing(&self) -> bool {
        self.settings
            .active_profile()
            .is_some_and(|p| p.keep_existing)
    }

    /// What goes on the active player (the whole library by default).
    pub fn selection(&self) -> crate::selection::Selection {
        self.settings
            .active_profile()
            .map(|p| p.selection.clone())
            .unwrap_or_default()
    }

    pub fn excluded_albums(&self) -> Vec<String> {
        self.settings
            .excluded_albums
            .split([',', '\n', ';'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

// What a test has plugged in, in place of what this computer has.
#[cfg(test)]
thread_local! {
    pub(crate) static PLUGGED_IN: std::cell::RefCell<Option<Vec<DetectedDevice>>> =
        const { std::cell::RefCell::new(None) };
}

/// Every Zune on USB, as players. Opening one to read its space is quick, and
/// skipped when the bus has none.
fn detect_zunes() -> Vec<DetectedDevice> {
    crate::zune::device::list()
        .iter()
        .map(|z| DetectedDevice::new(&z.uri(), "", PlayerKind::Zune))
        .collect()
}

pub(super) fn fnv64(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // splitmix64 finalizer: spread nearby inputs
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::tests::test_config;
    use super::*;

    /// Folders saved before the check: one in the library goes, one on an
    /// unplugged player stays, and the user is told.
    #[test]
    fn saved_folders_in_the_library_are_forgotten_and_said_so() {
        let tmp = tempfile::tempdir().unwrap();
        let share = tmp.path().join("Music").to_string_lossy().into_owned();
        fs::create_dir_all(&share).unwrap();
        let away = "/Volumes/no such player/MUSIC";
        let mut config = test_config(away, PlayerKind::Cinder);
        config.settings.source_dir = share.clone();
        let profile = config.settings.active_profile_mut();
        profile.sd_drive = storage::join(&share, &["MUSIC"]);
        profile.sd_serial = "nas".into();
        assert!(config.drop_refused_drives());
        let profile = config.settings.active_profile().unwrap();
        assert_eq!(profile.internal_drive, away);
        assert_eq!(
            (profile.sd_drive.as_str(), profile.sd_serial.as_str()),
            ("", "")
        );
        let said = config.settings.notices.join("\n");
        assert!(said.contains("WM1A") && said.contains(&share), "{said}");
        assert!(!config.drop_refused_drives(), "said once");
        // the library's own drive is the user's to allow, so it stays saved
        let player = tmp.path().join("Player/MUSIC");
        fs::create_dir_all(&player).unwrap();
        config.settings.active_profile_mut().allow_same_volume = false;
        config.settings.active_profile_mut().sd_drive = player.to_string_lossy().into_owned();
        assert!(!config.drop_refused_drives());
    }
}
