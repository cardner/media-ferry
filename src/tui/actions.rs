//! What the menu does without a screen of its own: playlists, AudioMuse,
//! plays and the iPod's database. Each looks first, asks, and then writes.

use super::confirm::ConfirmAction;
use super::task::TaskResult;
use super::App;
use crate::audiomuse;
use crate::likes;
use crate::sync::{self, confirmed};
use crate::util::format::plural;

impl App {
    /// Playlists on the player. On an iPod: every source planned together,
    /// then an offer to pull AudioMuse and Navidrome now. On a Walkman: the
    /// library playlists, then an offer to pull AudioMuse mixes.
    pub(super) fn do_playlists(&mut self) {
        let sources = crate::playlists::pull_sources(&self.config);
        if self.config.is_ipod() && crate::playlists::ipod_target(&self.config).is_some() {
            let config = self.config.clone();
            self.spawn("Planning playlists", move |p| {
                p("Reading playlists...", 0, 0);
                TaskResult::Playlists {
                    title: "Playlists — iPod (library, AudioMuse, Navidrome)".into(),
                    rows: crate::playlists::ipod_listing(&config).unwrap_or_default(),
                    sources,
                }
            });
            return;
        }
        let Some(report) = &self.report else {
            self.toast = "no scan data — press r".into();
            return;
        };
        let mut rows = Vec::new();
        if let Some(plan) = &report.plan {
            for (name, tracks) in &plan.playlist {
                rows.push(format!("{name}  {}", plural(tracks.len(), "track")));
            }
        }
        if rows.is_empty() {
            rows.push("no playlists found".into());
        }
        if self.config.settings.wifi_route().is_some() && audiomuse::configured(&self.config) {
            rows.push(String::new());
            rows.push(
                "AudioMuse mixes need the Walkman's cable: they cannot be pulled over Wi-Fi."
                    .into(),
            );
        }
        self.finish_playlists("Playlists", rows, &sources);
    }

    /// Shows them, and offers to pull from the services that are set up.
    pub(super) fn finish_playlists(&mut self, title: &str, rows: Vec<String>, sources: &[&str]) {
        self.show_text(title, rows);
        if sources.is_empty() {
            return;
        }
        let from = sources.join(" and ");
        let question = match self.config.is_ipod() {
            true => format!("Pull {from} now and preview the iPod's playlists?"),
            false => format!("Pull {from} now?"),
        };
        self.ask(&question, ConfirmAction::PullPlaylists);
    }

    pub(super) fn pull_playlists(&mut self) {
        let mut config = self.config.clone();
        self.spawn("Pulling playlists", move |p| {
            let _ = config.refresh_drives();
            let mut status = |msg: &str| p(msg, 0, 0);
            TaskResult::PlaylistsPulled(crate::playlists::pull_ipod(&config, &mut status))
        });
    }

    pub(super) fn finish_pull(&mut self, pulled: crate::playlists::Pulled) {
        if !pulled.error.is_empty() {
            self.show_text("Playlists", vec![pulled.error]);
            return;
        }
        self.show_text("Playlists preview — nothing written yet", pulled.rows);
        self.confirm.playlists = Some(pulled.plan);
        self.ask(
            "Write these playlists to the iPod and copy their missing tracks?",
            ConfirmAction::ApplyPlaylists,
        );
    }

    pub(super) fn write_playlists(&mut self) {
        let Some(plan) = self.confirm.playlists.take() else {
            return;
        };
        let mut config = self.config.clone();
        self.spawn("Writing playlists", move |p| {
            let done = confirmed::write_playlists(&mut config, &plan, p);
            TaskResult::Logs {
                title: "Playlists updated".into(),
                rescan: done.is_ok(),
                logs: done.unwrap_or_else(|why| vec![why]),
            }
        });
    }

    pub(super) fn do_audiomuse(&mut self) {
        self.config.import_device_credentials();
        if audiomuse::android_blocks_audiomuse(&self.config) {
            self.toast = format!("AudioMuse skipped ({})", self.config.kind());
            return;
        }
        if self.config.settings.wifi_route().is_some() {
            self.toast = "AudioMuse mixes need the Walkman's cable".into();
            return;
        }
        if !audiomuse::configured(&self.config) {
            self.toast = "AudioMuse not configured — set its URL in Settings".into();
            return;
        }
        let config = self.config.clone();
        self.spawn("Fetching AudioMuse", move |p| {
            let mut status = |msg: &str| p(msg, 0, 0);
            TaskResult::AudioMuse(audiomuse::prepare(&config, &mut status))
        });
    }

    pub(super) fn finish_audiomuse(&mut self, preview: audiomuse::PullResult) {
        if !preview.skipped.is_empty() {
            self.toast = preview.skipped;
            return;
        }
        let rows = audiomuse::preview_rows(&preview);
        if !preview.error.is_empty() {
            self.show_text("AudioMuse failed", rows);
            return;
        }
        self.show_text("AudioMuse preview — nothing written yet", rows);
        let question = match preview.ipod {
            true => "Write these playlists to the iPod and copy their missing tracks?",
            false => "Write mixes and scores to the Walkman?",
        };
        self.ask(question, ConfirmAction::AudioMuse);
    }

    pub(super) fn start_audiomuse(&mut self) {
        let config = self.config.clone();
        self.spawn("Writing AudioMuse", move |p| {
            p("Writing mixes and scores...", 0, 0);
            let mut status = |msg: &str| p(msg, 0, 0);
            let preview = audiomuse::prepare(&config, &mut status);
            let result = audiomuse::commit(&preview, false);
            let mut logs = audiomuse::preview_rows(&result);
            if !result.error.is_empty() || !result.skipped.is_empty() {
                // why it stopped is the last thing that happened
                logs.rotate_left(1);
            }
            // iPod: copy the mixes' missing tracks and list the mixes in the iTunesDB
            let ipod = result.ipod && result.written;
            if ipod {
                logs.extend(sync::sync_playlist_tracks(&config, p).logs);
            }
            TaskResult::Logs {
                title: "AudioMuse complete".into(),
                logs,
                rescan: ipod,
            }
        });
    }

    pub(super) fn do_scrobbles(&mut self) {
        let files = crate::likes::list_scrobble_files(&self.config);
        if files.is_empty() {
            self.show_text(
                "Scrobbles",
                vec![crate::likes::missing_scrobble_message(&self.config).into()],
            );
            return;
        }
        let rows: Vec<String> = files
            .iter()
            .map(|f| format!("{}: {} pending", f.path, f.pending))
            .collect();
        self.show_text("Scrobbles", rows);
        self.ask(
            "Upload these plays to ListenBrainz and clear them?",
            ConfirmAction::Scrobbles,
        );
    }

    pub(super) fn start_scrobbles(&mut self) {
        let config = self.config.clone();
        self.spawn("Uploading scrobbles", move |p| {
            p("Uploading to ListenBrainz...", 0, 0);
            let result = likes::upload_scrobbles(&config, false);
            TaskResult::Logs {
                title: "Scrobble upload complete".into(),
                logs: result.logs,
                rescan: false,
            }
        });
    }

    pub(super) fn ask_ipod_db(&mut self) {
        let music = self.config.internal_drive();
        if music.is_empty() || !std::path::Path::new(&music).is_dir() {
            self.toast = "iPod not connected — plug it in and try again".into();
            return;
        }
        let rows = vec![
            format!("Music folder: {music}"),
            String::new(),
            "Reads the tags of every song in this folder (and .m3u8 playlists in it and".into(),
            "in /Playlists), then rewrites iPod_Control/iTunes/iTunesDB and signs it.".into(),
            "Nothing is copied from the library. Plays, ratings and track ids are kept;".into(),
            "the old database is kept as iTunesDB.prev.".into(),
            "Album covers (cover.jpg etc., else embedded art) are written to".into(),
            "iPod_Control/Artwork; only new or changed covers are rendered.".into(),
        ];
        self.show_text("Rebuild iTunesDB", rows);
        self.ask("Rebuild the iPod's iTunesDB now?", ConfirmAction::IpodDb);
    }

    pub(super) fn start_ipod_db(&mut self) {
        let mut config = self.config.clone();
        self.spawn("Rebuilding iTunesDB", move |p| {
            let _ = config.refresh_drives();
            let result = sync::rebuild_ipod_database(&config, p);
            TaskResult::Logs {
                title: if result.failed == 0 {
                    "iTunesDB rebuilt".into()
                } else {
                    "iTunesDB not rebuilt".into()
                },
                logs: result.logs,
                rescan: false,
            }
        });
    }
}
