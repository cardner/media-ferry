//! What the screens show of the player's drives.
//!
//! Asking a drive can take a while: a Zune has to be opened, a player over adb
//! starts a program, a network share can be asleep. So a thread asks, and the
//! screens draw the last answer. That is for showing only: a sync asks the
//! drives itself, just before it writes.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use crate::ipod::Firmware;
use crate::library::Library;
use crate::musicos::Storage;
use crate::player::PlayerKind;
use crate::storage;
use crate::sync::AppConfig;
use crate::walkman;

/// How old an answer may get before the drives are asked again.
const KEEP: Duration = Duration::from_secs(2);
/// How long a frame waits for the first answer about another player. A drive in
/// this computer answers well within it, so its numbers are there at once.
const FIRST: Duration = Duration::from_millis(40);

/// The settings that say where the library and the player are. Reading them
/// asks no drive.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Places {
    library: Vec<String>,
    kind: PlayerKind,
    internal: String,
    sd: String,
    dest: String,
    firmware: String,
}

impl Places {
    pub fn of(config: &AppConfig) -> Self {
        let profile = config.settings.active_profile();
        let text = |field: fn(&walkman::DeviceProfile) -> &String| {
            profile.map(|p| field(p).clone()).unwrap_or_default()
        };
        Self {
            library: [
                std::slice::from_ref(&config.settings.source_dir),
                &config.settings.extra_source_dirs,
            ]
            .concat(),
            kind: config.settings.device_kind(),
            internal: match config.settings.wifi_route() {
                Some(route) => route.folder(Storage::Internal),
                None => text(|p| &p.internal_drive),
            },
            sd: config.sd_drive(),
            dest: config.dest_choice(),
            firmware: text(|p| &p.ipod_firmware),
        }
    }
}

/// What an answer is for.
#[derive(Clone, Default, PartialEq, Eq)]
struct Asked {
    places: Places,
    /// The players the Devices screen lists.
    detected: Vec<String>,
}

impl Asked {
    fn of(config: &AppConfig) -> Self {
        Self {
            places: Places::of(config),
            detected: config.detected.iter().map(|d| d.internal.clone()).collect(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct DriveView {
    /// The library, as found on this computer.
    pub source: Library,
    /// The player's music folders, and the one of them music goes to.
    pub internal: String,
    pub sd: String,
    pub dest: String,
    /// Whether the player is there; `None` until it was looked for.
    pub connected: Option<bool>,
    /// Folder, total bytes and free bytes, of each drive that answered.
    space: Vec<(String, u64, u64)>,
    /// Folder of each drive, and how Settings names it: with label and serial.
    mounts: Vec<(String, String)>,
    /// What the files of the players that are there say of an iPod's firmware.
    firmware: Vec<(String, Firmware)>,
}

impl DriveView {
    /// What the settings alone say.
    fn unread(places: &Places) -> Self {
        let dest = match places.dest.as_str() {
            walkman::DEST_SD => &places.sd,
            _ => &places.internal,
        };
        Self {
            source: Library::new(places.library.iter().cloned()),
            internal: places.internal.clone(),
            sd: places.sd.clone(),
            dest: dest.clone(),
            ..Self::default()
        }
    }

    /// Asks the drives, which can take seconds. A drive keeps the name it has in
    /// `last` while its size stays the same: asking for its serial can mean
    /// starting a program.
    pub fn read(config: &AppConfig, source: Library, last: &Self) -> Self {
        let _span = crate::trace::span_over("tui.read_drives", 4.0);
        let (internal, sd) = (config.internal_drive(), config.sd_drive());
        let mut space = Vec::new();
        let mut mounts = Vec::new();
        for path in [&internal, &sd].into_iter().filter(|p| !p.is_empty()) {
            let usage = storage::disk_usage(path);
            space.extend(usage.map(|(total, free)| (path.clone(), total, free)));
            let size = |usage: Option<(u64, u64)>| usage.map(|(total, _)| total);
            let name = last
                .named(path)
                .filter(|_| size(last.space(path)) == size(usage))
                .unwrap_or_else(|| walkman::describe_mount(path));
            mounts.push((path.clone(), name));
        }
        let player = config.settings.active_profile();
        let firmware = config
            .detected
            .iter()
            .map(|d| &d.internal)
            .chain(
                player
                    .filter(|p| p.device_kind == PlayerKind::Ipod)
                    .map(|p| &p.internal_drive),
            )
            .filter_map(|path| Some((path.clone(), walkman::ipod_firmware_known(path, "")?)))
            .collect();
        Self {
            source,
            dest: config.dest_drive(),
            connected: Some(config.dest_is_connected()),
            internal,
            sd,
            space,
            mounts,
            firmware,
        }
    }

    /// Total and free bytes of the drive `path` is on, if it answered.
    pub fn space(&self, path: &str) -> Option<(u64, u64)> {
        let found = self.space.iter().find(|(p, _, _)| p == path);
        found.map(|(_, total, free)| (*total, *free))
    }

    fn named(&self, path: &str) -> Option<String> {
        let found = self.mounts.iter().find(|(p, _)| p == path);
        found.map(|(_, name)| name.clone())
    }

    /// `path` with the label and serial of its drive, once that was asked.
    pub fn mount(&self, path: &str) -> String {
        self.named(path).unwrap_or_else(|| match path {
            "" => "(none)".into(),
            _ => path.into(),
        })
    }

    /// Short name of the firmware of the iPod at `path`: the one its settings
    /// name, else the one found on it. Empty when neither tells.
    pub fn firmware(&self, path: &str, setting: &str) -> &'static str {
        let found = || self.firmware.iter().find(|(p, _)| p == path);
        Firmware::parse_setting(setting)
            .or_else(|| found().map(|(_, firmware)| *firmware))
            .map_or("", |firmware| firmware.short_label())
    }

    pub fn dest_is_internal(&self) -> bool {
        storage::fold_path(&self.dest) == storage::fold_path(&self.internal)
    }
}

/// The last answer, and the thread that is asking for the next one.
#[derive(Default)]
pub(super) struct Drives {
    view: DriveView,
    asked: Asked,
    /// When `view` was read; `None` when it is time to ask again.
    read_at: Option<Instant>,
    waiting: Option<(Asked, Receiver<DriveView>)>,
    /// Held by the thread that is talking to the player: a Zune can be open only
    /// once, and a sync must not find it taken.
    player: Arc<Mutex<()>>,
}

impl Drives {
    pub fn view(&self) -> &DriveView {
        &self.view
    }

    /// Shows drives that are not there: folder, total bytes and free bytes.
    #[cfg(all(test, target_os = "macos"))]
    pub fn pretend(&mut self, config: &AppConfig, connected: bool, space: &[(&str, u64, u64)]) {
        self.asked = Asked::of(config);
        self.view = DriveView {
            connected: Some(connected),
            space: space
                .iter()
                .map(|(path, total, free)| (path.to_string(), *total, *free))
                .collect(),
            ..DriveView::unread(&self.asked.places)
        };
    }

    /// For a task's thread, to hold (`hold`) for as long as the task runs.
    pub fn player(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.player)
    }

    /// Before each frame: takes in an answer that came, and asks again when it
    /// is time. While a task runs the player is the task's alone. True when a
    /// drive goes by another name now, which Settings keeps.
    pub fn poll(&mut self, config: &AppConfig, busy: bool) -> bool {
        let names = self.view.mounts.clone();
        self.renew(config, busy);
        names != self.view.mounts
    }

    fn renew(&mut self, config: &AppConfig, busy: bool) {
        let now = Asked::of(config);
        let changed = now != self.asked;
        if changed {
            // never one player's numbers under another's name
            self.view = DriveView::unread(&now.places);
            self.asked = now;
            self.read_at = None;
        }
        self.take_answer(Duration::ZERO);
        if busy {
            // a task can change what is on the player: ask as soon as it ends
            self.read_at = None;
            return;
        }
        let due = self.read_at.is_none_or(|at| at.elapsed() >= KEEP);
        if !due || self.waiting.is_some() {
            return;
        }
        self.ask(config.clone());
        if changed {
            self.take_answer(FIRST);
        }
    }

    fn ask(&mut self, config: AppConfig) {
        let (send, answer) = mpsc::channel();
        let player = self.player();
        self.waiting = Some((self.asked.clone(), answer));
        // after a task any drive may be another one
        let last = match self.read_at {
            Some(_) => self.view.clone(),
            None => DriveView::default(),
        };
        thread::spawn(move || {
            let source = config.library();
            // a task that has it needs it for longer than this can wait: with
            // no answer, the next frame without a task asks again
            let _held = match player.try_lock() {
                Ok(held) => held,
                Err(TryLockError::Poisoned(held)) => held.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            let _ = send.send(DriveView::read(&config, source, &last));
        });
    }

    fn take_answer(&mut self, wait: Duration) {
        let Some((asked, answer)) = &self.waiting else {
            return;
        };
        let answer = match wait.is_zero() {
            true => answer.try_recv().map_err(|e| e == TryRecvError::Empty),
            false => answer
                .recv_timeout(wait)
                .map_err(|e| e == RecvTimeoutError::Timeout),
        };
        match answer {
            Err(true) => return,
            // for a player that is no longer the one shown: ask anew
            Ok(view) if *asked == self.asked => {
                self.view = view;
                self.read_at = Some(Instant::now());
            }
            Ok(_) | Err(_) => {}
        }
        self.waiting = None;
    }

    /// Before the program ends: lets a read finish, as a Zune left in the
    /// middle of one answers wrongly the next time.
    pub fn finish(&mut self) {
        self.take_answer(Duration::from_secs(2));
    }

    /// Takes in what a task read with these settings.
    pub fn know(&mut self, config: &AppConfig, view: DriveView) {
        self.waiting = None;
        self.asked = Asked::of(config);
        self.view = view;
        self.read_at = Some(Instant::now());
    }

    /// Asks at once and waits, for tests and the README's pictures.
    #[cfg(test)]
    pub fn read_now(&mut self, config: &AppConfig) {
        let view = DriveView::read(config, config.library(), &DriveView::default());
        self.know(config, view);
    }
}

/// Takes the player for as long as the answer is kept, waiting for a read of
/// its drives to finish. A task that panicked does not keep it from the next.
pub(super) fn hold(player: &Mutex<()>) -> MutexGuard<'_, ()> {
    player.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walkman::{DeviceProfile, SyncSettings};
    use std::path::Path;

    /// Two saved players, `one` in use, each with a folder in `dir`.
    fn config(dir: &Path) -> AppConfig {
        let mut settings = SyncSettings::default();
        for key in ["one", "two"] {
            let music = dir.join(key).join("MUSIC");
            std::fs::create_dir_all(&music).unwrap();
            settings.devices.insert(
                key.into(),
                DeviceProfile {
                    name: key.into(),
                    device_kind: PlayerKind::Cinder,
                    internal_drive: music.to_string_lossy().into_owned(),
                    ..DeviceProfile::default()
                },
            );
        }
        settings.active_device = "one".into();
        AppConfig {
            settings,
            credentials: Default::default(),
            new_walkman: String::new(),
            detected: Vec::new(),
        }
    }

    /// Frames go by until `done`.
    fn poll_until(drives: &mut Drives, config: &AppConfig, done: fn(&Drives) -> bool) {
        let began = Instant::now();
        while !done(drives) {
            assert!(began.elapsed() < Duration::from_secs(20), "no answer");
            thread::sleep(Duration::from_millis(5));
            drives.poll(config, false);
        }
    }

    #[test]
    fn numbers_come_from_the_player_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        let mut drives = Drives::default();
        poll_until(&mut drives, &config, |d| d.view.connected.is_some());
        let one = config.internal_drive();
        assert_eq!(drives.view().connected, Some(true));
        assert_eq!(drives.view().dest, one);
        assert!(drives.view().dest_is_internal());
        assert!(drives
            .view()
            .space(&one)
            .is_some_and(|(total, _)| total > 0));

        // the other player: its own folder at once, and never the first's numbers
        config.settings.active_device = "two".into();
        drives.poll(&config, false);
        assert_eq!(drives.view().dest, config.internal_drive());
        assert_eq!(drives.view().space(&one), None);

        // unplugged: found out without anyone changing a setting
        poll_until(&mut drives, &config, |d| d.view.connected == Some(true));
        std::fs::remove_dir_all(dir.path().join("two")).unwrap();
        poll_until(&mut drives, &config, |d| d.view.connected == Some(false));
    }

    #[test]
    fn a_late_answer_about_another_player_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        let mut drives = Drives::default();
        // asked about the first, which answers only after the switch
        let (send, answer) = mpsc::channel();
        drives.waiting = Some((Asked::of(&config), answer));
        config.settings.active_device = "two".into();
        drives.poll(&config, false);
        assert_eq!(drives.view().connected, None);
        let late = DriveView {
            dest: "the first".into(),
            connected: Some(true),
            ..DriveView::default()
        };
        send.send(late).unwrap();
        drives.poll(&config, false);
        assert_eq!(drives.view().dest, config.internal_drive());
        poll_until(&mut drives, &config, |d| d.view.connected.is_some());
        assert_eq!(drives.view().dest, config.internal_drive());
    }

    #[test]
    fn a_task_has_the_player_to_itself() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut drives = Drives::default();
        drives.poll(&config, true);
        assert!(drives.waiting.is_none(), "asked while a task runs");

        // asked just as a task took the player: no answer, and asked again after
        let player = drives.player();
        let held = hold(&player);
        drives.ask(config.clone());
        let (_, answer) = drives.waiting.take().unwrap();
        assert!(answer.recv().is_err(), "read a player that a task has");
        drop(held);
        poll_until(&mut drives, &config, |d| d.view.connected.is_some());

        // the answer stays up during the next task, and is renewed at its end
        drives.poll(&config, true);
        assert_eq!(drives.view().connected, Some(true));
        assert!(drives.read_at.is_none());
        poll_until(&mut drives, &config, |d| d.read_at.is_some());
    }

    #[test]
    fn a_drive_is_named_once_and_anew_when_it_may_be_another() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let one = config.internal_drive();
        let mut drives = Drives::default();
        assert_eq!(drives.view().mount(&one), one);
        assert_eq!(drives.view().mount(""), "(none)");
        assert!(!drives.poll(&config, true), "nothing was read yet");
        drives.read_now(&config);
        let name = drives.view().mount(&one);
        assert!(name.starts_with(&one) && name.ends_with(']'), "{name}");

        let read =
            |last: &DriveView| DriveView::read(&config, Library::default(), last).mount(&one);
        let mut last = drives.view().clone();
        last.mounts[0].1 = "as before".into();
        assert_eq!(read(&last), "as before");
        // the size tells that another drive is there now
        last.space[0].1 += 1;
        assert_eq!(read(&last), name);
        // and so may a task have put one there
        drives.view.mounts[0].1 = "as before".into();
        drives.poll(&config, true);
        let began = Instant::now();
        while !drives.poll(&config, false) {
            assert!(began.elapsed() < Duration::from_secs(20), "no answer");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(drives.view().mount(&one), name);
    }

    #[test]
    fn a_task_that_panicked_gives_the_player_back() {
        let drives = Drives::default();
        let player = drives.player();
        let task = thread::spawn(move || {
            let _held = hold(&player);
            panic!("on purpose");
        });
        assert!(task.join().is_err());
        drop(hold(&drives.player()));
    }

    #[test]
    fn the_firmware_in_the_settings_beats_the_one_found() {
        let view = DriveView {
            firmware: vec![("/ipod".into(), Firmware::Rockbox)],
            ..DriveView::default()
        };
        assert_eq!(view.firmware("/ipod", ""), Firmware::Rockbox.short_label());
        assert_eq!(
            view.firmware("/ipod", "repriseos"),
            Firmware::RepriseOs.short_label()
        );
        assert_eq!(view.firmware("/other", ""), "");
    }
}
