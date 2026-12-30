//! Settings: what each row says and does. The rows themselves, and how they
//! are drawn, are in `crate::settings`.

use std::path::Path;

use crossterm::event::{KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::accounts::{accounts_status, secret_value, server_value, store_value};
use super::confirm::ConfirmAction;
use super::dashboard::player_kind_label;
use super::prompt::CLEAR;
use super::task::{SettingResult, TaskResult};
use super::updates::version_value;
use super::wifi::Want;
use super::{draw_page_header, App, Screen};
use crate::audiomuse;
use crate::catalog;
use crate::credentials::Credentials;
use crate::player::PlayerKind;
use crate::secrets::Store;
use crate::settings::{self, Account, Choice, Info, Job, PromptKind, SettingId, Switch, SyncStep};
use crate::sprites;
use crate::sync::{self, AppConfig};
use crate::ui::theme::{fg, AMBER};
use crate::ui::widgets;
use crate::update;
use crate::util::format::{self, plural};
use crate::walkman::{self, DeviceProfile};
use crate::zune::convert;

impl App {
    /// Writes `sync.json`. False (with a toast) when that fails.
    pub(super) fn save_settings(&mut self) -> bool {
        match self.config.persist() {
            Ok(()) => true,
            Err(e) => {
                self.toast = format!("could not save sync.json: {e}");
                false
            }
        }
    }

    /// Opens Settings where it was left.
    pub(super) fn open_settings(&mut self) {
        self.page.loaded = None;
        self.page.choosing = None;
        self.toast = self.config.settings.problem.clone();
        self.screen = Screen::Settings;
    }

    /// Reads what Settings shows, once: drawing only looks at what is here.
    pub(super) fn load_settings(&mut self) {
        let over = matches!(self.screen, Screen::Prompt | Screen::Confirm);
        let shown =
            self.screen == Screen::Settings || (over && self.overlay_parent == Screen::Settings);
        if shown && !self.busy && self.page.loaded.is_none() {
            self.page.loaded = Some(loaded_settings(self));
        }
    }

    pub(super) fn handle_settings(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return;
        }
        self.load_settings();
        let facts = self.page.loaded.as_ref().map(|l| l.facts);
        self.toast.clear();
        match self.page.key(key.code, &facts.unwrap_or_default()) {
            settings::Act::Nothing => {}
            settings::Act::Leave => self.screen = Screen::Dashboard,
            settings::Act::Change(row) => {
                self.page.loaded = None;
                self.change_setting(row);
            }
            settings::Act::Picked(choice, value) => {
                self.page.loaded = None;
                self.pick_setting(choice, value);
            }
        }
    }

    /// After "Find the player" in Settings.
    fn say_what_was_found(&mut self, changed: bool) {
        if self.save_settings() {
            self.say_mounts(changed);
        }
    }

    pub(super) fn say_mounts(&mut self, changed: bool) {
        let (internal, sd) = (self.config.internal_drive(), self.config.sd_drive());
        self.toast = if internal.is_empty() && sd.is_empty() {
            "Walkman not found — plug it in and press Enter again".into()
        } else if !self.config.settings.notices.is_empty() {
            std::mem::take(&mut self.config.settings.notices).join(" · ")
        } else {
            let drives = self.drives.view();
            format!(
                "{}  |  {}{}",
                drives.mount(&internal),
                drives.mount(&sd),
                if changed { " (updated)" } else { "" }
            )
        };
    }

    /// ⏎ on a row of Settings.
    fn change_setting(&mut self, row: &'static settings::Row) {
        match row.id {
            SettingId::Typed(kind) if row.kind == settings::Kind::Clearable => {
                let label = format!("{} › {}   ({CLEAR} clears it)", row.group, row.label);
                self.prompt(&label, kind);
            }
            SettingId::Typed(kind) => self.prompt(row.label, kind),
            SettingId::Choice(choice) => {
                let saved = saved_choice(&self.config, choice);
                self.page.choose(row, &saved);
            }
            SettingId::Switch(switch) => self.flip_setting(switch, row.label),
            SettingId::Job(job) => self.run_setting(job),
            SettingId::Info(_) => {}
        }
    }

    fn flip_setting(&mut self, switch: Switch, label: &str) {
        let on = match switch {
            Switch::PodcastsByShow => {
                self.toast = toggle_podcasts_by_show(&mut self.config);
                return;
            }
            Switch::SameVolume => {
                let profile = self.config.settings.active_profile_mut();
                profile.allow_same_volume = !profile.allow_same_volume;
                profile.allow_same_volume
            }
            Switch::UpdateCheck => {
                let settings = &mut self.config.settings;
                settings.update_check = !settings.update_check;
                settings.update_check
            }
            Switch::Sync(step) => toggle_sync_step(&mut self.config, step),
        };
        if self.save_settings() {
            self.toast = format!("{label}: {}", on_or_off(on));
        }
    }

    fn run_setting(&mut self, job: Job) {
        match job {
            Job::IndexLibrary => self.do_index_library(false),
            Job::IndexLibraryFull => self.do_index_library(true),
            Job::IndexPlayer => self.do_index_walkman(),
            Job::FindPlayer => {
                self.config.settings.auto_detect_drives = true;
                self.look_then(Self::say_what_was_found);
            }
            Job::WalkmanWifi => {
                let player = self.config.settings.active_profile();
                let want = match player.filter(|p| !p.wifi_serial.is_empty()) {
                    Some(p) => Want::Saved {
                        serial: p.wifi_serial.clone(),
                        last: p.wifi_address.clone(),
                    },
                    None => Want::Around,
                };
                self.open_wifi(want, Screen::Settings);
            }
            Job::ForgetWalkman => {
                let key = self.config.settings.active_device.clone();
                self.ask_to_forget(&key);
            }
            Job::OtherPlayers => self.open_devices(),
            Job::ChooseMusic => self.open_picker(),
            Job::Podcasts => self.dispatch("podcasts"),
            Job::DeleteOldCredentials => {
                self.ask(
                    "Delete the old credentials file? This cannot be undone.",
                    ConfirmAction::DeleteOldCredentials,
                );
                self.confirm.note = "It holds accounts that differ from the ones saved now.".into();
            }
            Job::CheckForUpdate => self.updates.start(update::Source::of_this_app(), true),
            Job::ReleaseNotes => {
                if let Some(new) = self.updates.available() {
                    let title = format!("What's new — Media Ferry {}", new.version);
                    let rows = new.notes.lines().map(String::from).collect();
                    self.show_text(&title, rows);
                }
            }
            Job::InstallUpdate => self.ask_to_update(),
            Job::Restart => self.ask_to_restart(),
            Job::CheckZune => self.check_zune(),
            Job::CheckListenBrainz => {
                if self.config.credentials.listenbrainz_ready() {
                    // the saved one, wherever it is
                    self.check_token(String::new());
                } else {
                    self.toast = "set the ListenBrainz token first".into();
                }
            }
        }
    }

    /// `value` was picked from a row's list.
    fn pick_setting(&mut self, choice: Choice, value: &str) {
        if value == saved_choice(&self.config, choice) {
            return;
        }
        match choice {
            Choice::ZuneLossless => {
                self.toast = toggle_zune_lossless(&mut self.config);
                return;
            }
            Choice::SecretStore if value == "1password" => {
                return self.prompt(
                    "1Password vault: a name, or Vault@account (empty: the usual one)",
                    PromptKind::Vault,
                );
            }
            Choice::SecretStore => return self.ask_to_move(value.into()),
            Choice::DeviceKind => {
                if let Some(kind) = PlayerKind::from_name(value) {
                    self.config.set_device_kind(kind);
                }
            }
            Choice::Destination => self.config.set_dest(value),
            Choice::IpodFirmware => {
                let saved = crate::ipod::Firmware::parse_setting(value);
                self.config.settings.active_profile_mut().ipod_firmware =
                    saved.map_or(String::new(), |firmware| firmware.name().into());
            }
        }
        if self.save_settings() && self.toast.is_empty() {
            self.toast = "saved".into();
        }
    }

    /// Settings ▸ Player ▸ Test the connection: the active Zune, else the first one plugged in.
    fn check_zune(&mut self) {
        let active = self.config.internal_drive();
        let path = if crate::zune::device::is_zune_path(&active) {
            Some(active)
        } else {
            crate::zune::device::first_plugged()
        };
        let Some(path) = path else {
            self.toast = "no Zune plugged in — plug it in and press Enter again".into();
            return;
        };
        let key_setting = self.config.settings.zune_key_file.clone();
        self.spawn("Checking the Zune", move |p| {
            p("Opening the Zune...", 0, 0);
            let result = crate::zune::device::check(&path, &key_setting)
                .map(|r| r.summary())
                .map_err(|e| e.to_string());
            TaskResult::Setting(SettingResult::ZuneChecked(result))
        });
    }

    pub(super) fn finish_setting(&mut self, result: SettingResult) {
        match result {
            SettingResult::TokenChecked { token, result } => self.finish_token_check(token, result),
            SettingResult::NavidromeKeyChecked { key, result } => {
                self.finish_navidrome_key(key, result);
            }
            SettingResult::AccountsSaved(result, done) => {
                self.finish_accounts(result.map(|creds| *creds), done);
            }
            SettingResult::SecretsMoved(to, result) => self.finish_move(to, result),
            SettingResult::Updated(version, result) => self.finish_update(version, result),
            SettingResult::PodcastIndexChecked(result) => {
                self.toast = match result {
                    Ok((true, _)) => "Podcast Index: the key and secret work".into(),
                    Ok((false, why)) => format!("saved, not verified: {why}"),
                    Err(why) => why,
                };
            }
            SettingResult::ZuneChecked(result) => {
                self.toast = result.unwrap_or_else(|why| format!("Zune: {why}"));
            }
            SettingResult::OldCopyArchived(result) => {
                self.toast = match result {
                    Ok(()) => "the item is in 1Password's archive".into(),
                    Err(why) => format!("the item is still in 1Password: {why}"),
                };
            }
            SettingResult::SecondFolder(folder, found) => self.finish_second_folder(folder, found),
            SettingResult::LibraryCounted(songs, all) => {
                self.toast = match (songs, all) {
                    (0, true) => "saved, but there are no songs in that folder".into(),
                    (n, true) => format!("saved: {} found", plural(n, "song")),
                    (n, false) => format!("saved: more than {} found", plural(n, "song")),
                };
            }
        }
    }
}

/// What is saved, as `Choice::list` has it.
fn saved_choice(config: &AppConfig, choice: Choice) -> String {
    match choice {
        Choice::DeviceKind => config.kind().name().into(),
        Choice::Destination => config.dest_choice(),
        Choice::IpodFirmware => {
            let saved = config.settings.active_profile().map(|p| &p.ipod_firmware);
            match saved.and_then(|f| crate::ipod::Firmware::parse_setting(f)) {
                Some(firmware) => firmware.name().into(),
                None => "auto".into(),
            }
        }
        Choice::ZuneLossless if config.zune_lossless() => "wmal".into(),
        Choice::ZuneLossless => "aac".into(),
        Choice::SecretStore => match config.credentials.place.store {
            Store::File => "file".into(),
            Store::Keychain => "keychain".into(),
            Store::OnePassword => "1password".into(),
        },
    }
}

/// The name of what is saved, as its list has it.
fn choice_name(config: &AppConfig, choice: Choice) -> String {
    let saved = saved_choice(config, choice);
    choice
        .list()
        .iter()
        .find(|(value, ..)| *value == saved)
        .map_or(saved, |(_, name, _)| name.to_string())
}

/// One of the active player's space limits in GB; 0 is none.
pub(super) fn limit(config: &AppConfig, of: fn(&DeviceProfile) -> f64) -> f64 {
    config.settings.active_profile().map_or(0.0, of)
}

/// A space limit as shown, and `none` for 0.
fn limit_value(gb: f64, none: &str) -> String {
    match gb > 0.0 {
        true => format!("{gb} GB"),
        false => none.into(),
    }
}

fn on_or_off(on: bool) -> &'static str {
    match on {
        true => "on",
        false => "off",
    }
}

/// Everything Settings shows now. The only place that reads disks for it.
fn loaded_settings(app: &App) -> settings::Loaded {
    let config = &app.config;
    let model = config.settings.active_profile().map(|p| p.model.as_str());
    let facts = settings::Facts {
        ipod: config.is_ipod(),
        zune: config.is_zune(),
        // one not plugged in since models were saved may be either
        zune_hd: config.is_zune()
            && model.is_none_or(|m| {
                m.is_empty() || sprites::picture(PlayerKind::Zune, m) == sprites::Picture::ZuneHd
            }),
        card_slot: config.settings.has_sd_slot(),
        paired: !wifi_serial(config).is_empty(),
        early_ipod: config.is_ipod()
            && walkman::ipod_is_early(&config.internal_drive()) != Some(false),
        old_credentials: crate::credentials::old_file().is_some(),
        update: app.updates.available().is_some(),
        replaced: app.updates.replaced.is_some(),
    };
    let values = settings::ROWS
        .iter()
        .filter(|row| row.applies(&facts))
        .map(|row| (row.id, settings_value(app, row.id)))
        .collect();
    settings::Loaded {
        facts,
        values,
        status: [
            library_status(app),
            player_status(config),
            accounts_status(app),
            settings::Status {
                text: match config.settings.sync_steps.likes {
                    true => "likes included".into(),
                    false => "likes left out".into(),
                },
                amber: false,
            },
            about_status(app),
        ],
    }
}

fn about_status(app: &App) -> settings::Status {
    let news = match (app.updates.available(), &app.updates.replaced) {
        (Some(new), _) => format!("{} is ready", new.version),
        (None, Some(_)) => "restart to update".into(),
        _ => String::new(),
    };
    settings::Status {
        amber: !news.is_empty(),
        text: match news.is_empty() {
            true if crate::channel::DEV => format!("version {} (dev)", update::CURRENT),
            true => format!("version {}", update::CURRENT),
            false => news,
        },
    }
}

fn library_status(app: &App) -> settings::Status {
    let config = &app.config;
    let folder = config.source_dir();
    let wrong = if !config.settings.problem.is_empty() {
        "sync.json is damaged"
    } else if folder.is_empty() {
        "no music folder yet"
    } else if config
        .library()
        .folders()
        .iter()
        .any(|f| !Path::new(f).is_dir())
    {
        "folder not connected"
    } else if config.library().overlap().is_some() {
        "one music folder is in the other"
    } else if sync::library_problem(config).is_some() {
        "no music or playlists there"
    } else {
        ""
    };
    let text = match indexed(app, catalog::KIND_SOURCE) {
        _ if !wrong.is_empty() => wrong.into(),
        Some((songs, _)) => format!("{} tracks indexed", grouped(songs)),
        None => "not indexed yet".into(),
    };
    settings::Status {
        text,
        amber: !wrong.is_empty(),
    }
}

fn player_status(config: &AppConfig) -> settings::Status {
    let name = config.device_name();
    settings::Status {
        text: match config.dest_is_connected() {
            true => name,
            false => format!("{name}, unplugged"),
        },
        amber: false,
    }
}

fn wifi_serial(config: &AppConfig) -> &str {
    let player = config.settings.active_profile();
    player.map_or("", |p| &p.wifi_serial)
}

/// How the active player stands over Wi-Fi.
fn wifi_value(config: &AppConfig) -> String {
    let settings = &config.settings;
    let Some(player) = settings
        .active_profile()
        .filter(|p| !p.wifi_serial.is_empty())
    else {
        return "not paired".into();
    };
    match (settings.wifi_route(), settings.wifi_trouble()) {
        (Some(_), _) => format!("connected, at {}", player.wifi_address),
        (None, Some(why)) => format!("not reached: {why}"),
        (None, None) if config.dest_is_connected() => "paired; its cable is used now".into(),
        (None, None) => "paired".into(),
    }
}

/// How many files an index holds, and when it was made; None before the first.
fn indexed(app: &App, kind: &str) -> Option<(u64, f64)> {
    let coverage = &app.report.as_ref()?.catalog_coverage;
    let info = coverage.get(kind)?.as_ref()?;
    (info.scanned_at > 0.0).then_some((info.file_count as u64, info.scanned_at))
}

fn index_value(app: &App, kind: &str) -> String {
    match indexed(app, kind) {
        Some((songs, at)) => format!("{} tracks, {}", grouped(songs), format::ago_short(at)),
        None => "never".into(),
    }
}

/// `4210` as `4,210`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Is a Sync switch on?
pub(super) fn sync_step_on(config: &AppConfig, step: SyncStep) -> bool {
    let steps = &config.settings.sync_steps;
    match step {
        SyncStep::Likes => steps.likes,
        SyncStep::Navidrome => steps.navidrome,
        SyncStep::AudioMuse => steps.audiomuse,
        SyncStep::ArtistPictures => steps.artist_pictures,
        SyncStep::PodcastFeeds => steps.podcast_feeds,
        SyncStep::ListenBrainzPlays => config
            .settings
            .active_profile()
            .is_none_or(|p| p.ipod_listenbrainz_plays),
    }
}

/// Flip a Sync switch; returns its new state.
pub(super) fn toggle_sync_step(config: &mut AppConfig, step: SyncStep) -> bool {
    let on = !sync_step_on(config, step);
    let steps = &mut config.settings.sync_steps;
    match step {
        SyncStep::Likes => steps.likes = on,
        SyncStep::Navidrome => steps.navidrome = on,
        SyncStep::AudioMuse => steps.audiomuse = on,
        SyncStep::ArtistPictures => steps.artist_pictures = on,
        SyncStep::PodcastFeeds => steps.podcast_feeds = on,
        SyncStep::ListenBrainzPlays => {
            config.settings.active_profile_mut().ipod_listenbrainz_plays = on;
        }
    }
    on
}

/// "on", "off", and why an on switch does nothing right now.
pub(super) fn sync_step_value(config: &AppConfig, step: SyncStep) -> String {
    if !sync_step_on(config, step) {
        return "off".into();
    }
    let missing = match step {
        SyncStep::Navidrome if !crate::navidrome::configured(config) => "Navidrome",
        SyncStep::AudioMuse if !audiomuse::configured(config) => "AudioMuse",
        SyncStep::ListenBrainzPlays if !config.credentials.listenbrainz_ready() => "ListenBrainz",
        _ => return "on".into(),
    };
    format!("on, but {missing} is not set up")
}

/// Why the player has no use for `ipod_podcasts_by_show`; empty when it does.
fn no_podcasts_by_show(config: &AppConfig) -> &'static str {
    let Some(p) = config
        .settings
        .active_profile()
        .filter(|_| config.is_ipod())
    else {
        return "not an iPod";
    };
    match crate::walkman::ipod_is_early(&p.internal_drive) {
        Some(true) => "",
        Some(false) => "only for 1st to 3rd generation iPods",
        None => "connect the iPod",
    }
}

fn podcasts_by_show_value(config: &AppConfig) -> String {
    let why = no_podcasts_by_show(config);
    let profile = config.settings.active_profile();
    match profile.is_some_and(|p| p.ipod_podcasts_by_show) {
        on if !why.is_empty() => format!("{} · {why}", on_or_off(on)),
        on => on_or_off(on).into(),
    }
}

/// Switches whether iTunes' podcasts are listed by show; returns what to say.
fn toggle_podcasts_by_show(config: &mut AppConfig) -> String {
    let why = no_podcasts_by_show(config);
    if !why.is_empty() {
        return why.into();
    }
    let profile = config.settings.active_profile_mut();
    profile.ipod_podcasts_by_show = !profile.ipod_podcasts_by_show;
    let on = profile.ipod_podcasts_by_show;
    if let Err(e) = config.persist() {
        return format!("could not save sync.json: {e}");
    }
    if on {
        "the next sync gives podcasts from iTunes a playlist per show, and removes iTunes' own that repeat one"
            .into()
    } else {
        "the next sync takes those playlists and composers off again".into()
    }
}

/// Switches this Zune between AAC and WMA Lossless; returns what to say.
fn toggle_zune_lossless(config: &mut AppConfig) -> String {
    if !config.is_zune() {
        return "only for a Zune".into();
    }
    let on = !config.zune_lossless();
    config.settings.active_profile_mut().zune_lossless = on;
    if let Err(e) = config.persist() {
        return format!("could not save sync.json: {e}");
    }
    if on {
        "lossless music goes on as WMA Lossless; copies already on it are sent again while they fit"
            .into()
    } else {
        "lossless music goes on as AAC 256k; lossless copies are sent again as AAC".into()
    }
}

/// A folder, and whether it is there now.
fn folder_value(path: String) -> String {
    if path.is_empty() {
        "(empty)".into()
    } else if Path::new(&path).is_dir() {
        path
    } else {
        format!("{path} · not connected now")
    }
}

/// What a row shows as its value now.
fn settings_value(app: &App, id: SettingId) -> String {
    let config = &app.config;
    match id {
        SettingId::Typed(kind) => typed_value(app, kind),
        SettingId::Choice(choice) => match choice {
            Choice::DeviceKind | Choice::Destination | Choice::ZuneLossless => {
                choice_name(config, choice)
            }
            Choice::IpodFirmware => ipod_firmware_value(config),
            Choice::SecretStore => store_value(&config.credentials.place),
        },
        SettingId::Switch(switch) => match switch {
            Switch::PodcastsByShow => podcasts_by_show_value(config),
            Switch::SameVolume => on_or_off(config.guard().allow_same_volume).into(),
            Switch::UpdateCheck => on_or_off(config.settings.update_check).into(),
            Switch::Sync(step) => sync_step_value(config, step),
        },
        SettingId::Job(job) => job_value(app, job),
        SettingId::Info(info) => match info {
            Info::CredentialsFile if config.credentials.problem.is_empty() => {
                Credentials::path().display().to_string()
            }
            Info::CredentialsFile => config.credentials.problem.clone(),
            Info::Version => version_value(app),
            Info::DataFolder => crate::paths::data_root().display().to_string(),
        },
    }
}

fn typed_value(app: &App, kind: PromptKind) -> String {
    let config = &app.config;
    match kind {
        // no rows of Settings
        PromptKind::FirstFolder | PromptKind::Vault | PromptKind::WalkmanAddress => String::new(),
        PromptKind::MusicFolder => folder_value(config.source_dir()),
        PromptKind::SecondFolder => match config.settings.extra_source_dirs.as_slice() {
            [] => "none".into(),
            [one] => folder_value(crate::walkman::resolve_library_path(one)),
            // only by hand, in sync.json
            [one, more @ ..] => format!(
                "{} and {} more",
                folder_value(crate::walkman::resolve_library_path(one)),
                more.len()
            ),
        },
        PromptKind::PlaylistFolder => folder_value(config.playlist_dir()),
        PromptKind::Excluded if config.settings.excluded_albums.trim().is_empty() => "none".into(),
        PromptKind::Excluded => config.settings.excluded_albums.clone(),
        PromptKind::Name => config.device_name(),
        PromptKind::InternalMax => {
            limit_value(limit(config, |p| p.internal_max_gb), "what is free")
        }
        PromptKind::SdMax => limit_value(limit(config, |p| p.sd_max_gb), "what is free"),
        PromptKind::PodcastMax => limit_value(limit(config, |p| p.podcasts.max_gb), "no limit"),
        PromptKind::Internal => app.drives.view().mount(&config.internal_drive()),
        PromptKind::Sd => app.drives.view().mount(&config.sd_drive()),
        PromptKind::ZuneKeys => crate::zune::keys::status(&config.settings.zune_key_file),
        PromptKind::ZuneFfmpeg => {
            let line = convert::status(&config.settings.zune_ffmpeg);
            line.trim_start_matches("· ").into()
        }
        PromptKind::ZuneKeep => {
            let held = convert::held(&convert::cache_dir());
            let most = limit_value(config.settings.zune_keep_gb, "none");
            match held {
                0 => most,
                _ => format!("{most}, {} used", format::human_size(held)),
            }
        }
        PromptKind::Workers => config.settings.copy_workers.to_string(),
        PromptKind::Account(account) => account_value(&config.credentials, account),
    }
}

fn account_value(creds: &Credentials, account: Account) -> String {
    let field = account.field();
    let address = |url: &String| match url.is_empty() {
        true => "(empty)".into(),
        false => server_value(creds, field, url.clone()),
    };
    match account {
        Account::ListenBrainzUrl => server_value(creds, field, creds.listenbrainz_api()),
        Account::AudioMuseUrl => address(&creds.audiomuse_url),
        Account::NavidromeUrl => address(&creds.navidrome_url),
        Account::NavidromeUser if creds.navidrome_user.is_empty() => "(empty)".into(),
        Account::NavidromeUser => creds.navidrome_user.clone(),
        Account::NavidromePassword if creds.navidrome_uses_key() && creds.has(field) => {
            "saved, not used: there is an API key".into()
        }
        Account::ListenBrainzToken
        | Account::AudioMuseToken
        | Account::NavidromeKey
        | Account::NavidromePassword
        | Account::PodcastIndexKey
        | Account::PodcastIndexSecret
        | Account::FanartKey => secret_value(creds, field),
    }
}

fn job_value(app: &App, job: Job) -> String {
    let config = &app.config;
    match job {
        Job::IndexLibrary => index_value(app, catalog::KIND_SOURCE),
        Job::IndexPlayer if config.dest_is_internal() => index_value(app, catalog::KIND_INTERNAL),
        Job::IndexPlayer => index_value(app, catalog::KIND_SD),
        Job::IndexLibraryFull | Job::CheckZune | Job::ForgetWalkman => String::new(),
        Job::WalkmanWifi => wifi_value(config),
        Job::OtherPlayers => match config.settings.other_device_names() {
            others if others.is_empty() => "none".into(),
            others => others.join(", "),
        },
        Job::FindPlayer if config.settings.auto_detect_drives => "found by itself".into(),
        Job::FindPlayer => "stays where you typed it".into(),
        Job::ChooseMusic => config.selection().summary(),
        Job::Podcasts => match &app.podcast_note {
            Some(n) => format!("{} of {} followed", n.on, n.followed),
            None => "none".into(),
        },
        Job::CheckListenBrainz => {
            let creds = &config.credentials;
            if app.token_refused {
                "ListenBrainz refused the token".into()
            } else if !creds.listenbrainz_user.is_empty() {
                creds.listenbrainz_user.clone()
            } else if creds.listenbrainz_ready() {
                "not checked yet".into()
            } else {
                "not signed in".into()
            }
        }
        Job::DeleteOldCredentials => match crate::credentials::old_file() {
            Some(old) => old.display().to_string(),
            None => "deleted".into(),
        },
        Job::InstallUpdate => app.updates.available().map_or(String::new(), |new| {
            format!("{} · {}", new.version, format::human_size(new.size))
        }),
        Job::Restart => app.updates.replaced.clone().unwrap_or_default(),
        Job::ReleaseNotes => app
            .updates
            .available()
            .map_or(String::new(), |r| r.headline()),
        Job::CheckForUpdate if app.updates.checking() => "checking…".into(),
        Job::CheckForUpdate => match app.updates.checked_at() {
            0 => "never".into(),
            at => format!("last {}", format::ago_short(at as f64)),
        },
    }
}

pub(super) fn draw_settings(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = widgets::page(area);
    draw_page_header(frame, chunks[0], app, "Settings", &player_kind_label(app));
    if let Some(loaded) = &app.page.loaded {
        settings::draw(frame, chunks[2], &app.page, loaded);
    }
    let keys = [
        ("↑↓", "move"),
        ("←→", "section"),
        ("⏎", "change"),
        ("/", "search"),
        ("esc", "back"),
    ];
    // a message too long for beside the keys gets the row above the list
    let used: usize = keys
        .iter()
        .flat_map(|(k, l)| widgets::hint(k, l))
        .map(|s| s.width())
        .sum();
    let fits = Line::raw(app.toast.as_str()).width() + used < area.width as usize;
    if !fits {
        frame.render_widget(
            Paragraph::new(Span::styled(format!("  {}", app.toast), fg(AMBER))),
            chunks[1],
        );
    }
    widgets::footer(frame, chunks[3], &keys, if fits { &app.toast } else { "" });
}

/// The Settings value of the iPod firmware row: the saved choice, or what
/// "auto" found on the connected iPod.
fn ipod_firmware_value(config: &AppConfig) -> String {
    let Some(profile) = config
        .settings
        .active_profile()
        .filter(|_| config.is_ipod())
    else {
        return "— (not an iPod)".into();
    };
    let firmware = config
        .ipod_firmware()
        .unwrap_or(crate::ipod::Firmware::Stock);
    if crate::ipod::Firmware::parse_setting(&profile.ipod_firmware).is_some() {
        return firmware.name().into();
    }
    if !config.dest_is_connected() {
        return "auto (iPod not connected)".into();
    }
    let root = walkman::ipod_volume_of(&profile.internal_drive);
    let version = crate::ipod::device::rockbox_info(&root)
        .map(|i| i.version)
        .filter(|v| {
            !v.is_empty()
                && firmware != crate::ipod::Firmware::Stock
                && firmware != crate::ipod::Firmware::RepriseOs
        })
        .map(|v| format!(" {v}"))
        .unwrap_or_default();
    format!(
        "auto — {}{version} detected, music in {}",
        firmware.label(),
        firmware.music_folder()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::accounts::parse_store;
    use crate::tui::prompt::{is_secret_prompt, prompt_seed};
    use crate::tui::testing::{render, settings_app};

    #[test]
    fn settings_show_credentials_masked() {
        let mut app = App::new();
        app.config.credentials = crate::credentials::Credentials {
            listenbrainz_token: "abcd1234-secret".into(),
            listenbrainz_user: "walkfan".into(),
            audiomuse_url: "http://audiomuse.local:8000".into(),
            audiomuse_token: "am-secret-token".into(),
            podcastindex_key: "PIKEY-visible-start".into(),
            podcastindex_secret: "pisecret-tail".into(),
            ..Default::default()
        };
        app.screen = Screen::Settings;
        for account in [Account::PodcastIndexKey, Account::PodcastIndexSecret] {
            let kind = PromptKind::Account(account);
            assert!(is_secret_prompt(kind));
            assert_eq!(prompt_seed(&app, kind), "");
            assert_eq!(settings_value(&app, SettingId::Typed(kind)), "saved");
        }
        app.page.go_to(SettingId::Typed(PromptKind::Account(
            Account::ListenBrainzToken,
        )));
        app.load_settings();
        let body = render(&app, 120, 60);
        assert!(
            body.contains("▸ Token") && body.contains("ListenBrainz"),
            "{body}"
        );
        for hidden in ["abcd", "am-s", "PIKE", "pise"] {
            assert!(!body.contains(hidden), "{body}");
        }
        assert!(body.contains("walkfan"), "{body}");
        assert!(body.contains("https://api.listenbrainz.org"), "{body}");
        assert!(body.contains("http://audiomuse.local:8000"), "{body}");
        assert!(body.contains("http: not encrypted"), "{body}");
        assert!(body.contains("listenbrainz walkfan"), "{body}");
        // accents once crashed it, and a short password must not show either
        for secret in ["abcé", "pässwörd", "x"] {
            app.config.credentials.navidrome_password = secret.into();
            assert_eq!(
                settings_value(
                    &app,
                    SettingId::Typed(PromptKind::Account(Account::NavidromePassword))
                ),
                "saved"
            );
        }

        // a long result is not cut off beside the keys
        app.toast = "Podcast Index refused the key or secret: check both in Settings".into();
        for width in [80, 110, 160] {
            let body = render(&app, width, 40);
            assert!(body.contains(&app.toast), "{body}");
        }
        app.toast.clear();

        app.screen = Screen::Prompt;
        app.overlay_parent = Screen::Settings;
        app.prompt.label = "ListenBrainz token (- clears)".into();
        app.prompt.kind = PromptKind::Account(Account::ListenBrainzToken);
        app.prompt.typed = "pasted-token".into();
        app.prompt.cursor = app.prompt.typed.chars().count();
        let body = render(&app, 120, 40);
        assert!(!body.contains("pasted-token"), "{body}");
        assert!(body.contains("••••"), "{body}");
    }

    #[test]
    fn settings_open_where_they_were_left() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let mut app = settings_app(PlayerKind::Cinder);
        app.screen = Screen::Dashboard;
        // l goes to the ListenBrainz token, and asks for it without showing it
        press(&mut app, KeyCode::Char('l'));
        press(&mut app, KeyCode::Enter);
        assert!(
            app.screen == Screen::Prompt
                && app.prompt.kind == PromptKind::Account(Account::ListenBrainzToken)
        );
        assert!(app.prompt.label.contains("ListenBrainz") && app.prompt.label.contains("- clears"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('4'));
        press(&mut app, KeyCode::Esc);
        assert!(app.screen == Screen::Dashboard);
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.page.section(), crate::settings::Section::Sync);
        // the list of player types starts at this one; esc changes nothing
        app.page.go_to(SettingId::Choice(Choice::DeviceKind));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.page.choosing.as_ref().map(|c| c.at), Some(0));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Esc);
        assert!(app.page.choosing.is_none() && app.config.is_cinder());
        // moving secrets is asked about first
        app.page.go_to(SettingId::Choice(Choice::SecretStore));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == Screen::Confirm && !app.busy);
        assert!(app.confirm.action == ConfirmAction::MoveSecrets);
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Enter);
        assert!(app.screen == Screen::Settings && !app.busy);
    }

    #[test]
    fn every_setting_has_a_value_and_a_list_has_what_is_saved() {
        for kind in PlayerKind::ALL {
            let app = settings_app(kind);
            let loaded = loaded_settings(&app);
            for row in crate::settings::ROWS
                .iter()
                .filter(|r| r.applies(&loaded.facts))
            {
                let bare = [Job::IndexLibraryFull, Job::CheckZune]
                    .map(SettingId::Job)
                    .contains(&row.id);
                assert_eq!(
                    loaded.values[&row.id].is_empty(),
                    bare,
                    "{kind} {:?}",
                    row.id
                );
                if let SettingId::Choice(choice) = row.id {
                    let saved = saved_choice(&app.config, choice);
                    let there = choice.list().iter().any(|(value, ..)| *value == saved);
                    assert!(there, "{kind} {:?} {saved}", row.id);
                }
            }
        }
        // each firmware that can be picked is one that is understood
        for (value, ..) in Choice::IpodFirmware.list() {
            let read = crate::ipod::Firmware::parse_setting(value);
            assert_eq!(read.map_or("auto", |firmware| firmware.name()), *value);
        }
        let mut app = settings_app(PlayerKind::Cinder);
        assert!(library_status(&app).amber, "no folder");
        assert!(!accounts_status(&app).amber);
        app.token_refused = true;
        assert!(accounts_status(&app).amber);
        assert_eq!(
            accounts_status(&settings_app(PlayerKind::Ipod)).text,
            "none set up"
        );
        assert_eq!(grouped(4210), "4,210");
        assert_eq!(
            (grouped(999), grouped(1234567)),
            ("999".into(), "1,234,567".into())
        );
    }

    #[test]
    fn settings_say_where_secrets_are() {
        use crate::secrets::Store;
        let mut app = App::new();
        app.config.credentials = Default::default();
        let value = |app: &App, kind| settings_value(app, kind);
        assert!(value(&app, SettingId::Choice(Choice::SecretStore)).contains("only by you"));
        assert_eq!(
            value(
                &app,
                SettingId::Typed(PromptKind::Account(Account::ListenBrainzToken))
            ),
            "(empty)"
        );
        let place = &mut app.config.credentials.place;
        place.store = Store::OnePassword;
        place
            .held
            .insert("listenbrainz_token".into(), "op://Private/LB/token".into());
        assert_eq!(
            value(
                &app,
                SettingId::Typed(PromptKind::Account(Account::ListenBrainzToken))
            ),
            "from op://Private/LB/token"
        );
        assert!(value(&app, SettingId::Choice(Choice::SecretStore)).contains("1Password"));
        assert_eq!(saved_choice(&app.config, Choice::SecretStore), "1password");

        let parse = |s: &str| parse_store(s);
        let none = String::new;
        assert_eq!(parse(" File "), Some((Store::File, none(), none())));
        assert_eq!(parse("keychain"), Some((Store::Keychain, none(), none())));
        assert_eq!(
            parse("1Password My Vault@my.1password.com"),
            Some((
                Store::OnePassword,
                "My Vault".into(),
                "my.1password.com".into()
            ))
        );
        assert_eq!(
            parse("1password"),
            Some((Store::OnePassword, none(), none()))
        );
        assert_eq!(
            (parse("dropbox"), parse(""), parse("file x")),
            (None, None, None)
        );
    }
}
