//! What a scan found, ready for the screens.
//!
//! Making the list of changes, counting the plays and choosing the episodes
//! read files on the player, which can take seconds. So the task that scanned
//! does it, and the screens are only handed the result.

use super::dashboard::{action_enabled, source_planned_bytes};
use super::podcasts::PodcastNote;
use super::task::TaskResult;
use crate::playlists::SyncPlaylists;
use crate::podcast::screen::{Player, PodcastScreen};
use crate::podcast::store::Store;
use crate::sync::confirmed::Preview;
use crate::sync::{self, AppConfig, ScanReport};

/// A report, the settings it was made with, and what a sync by it would change.
pub(super) struct Scanned {
    pub config: AppConfig,
    pub report: ScanReport,
    pub changes: sync::Changes,
}

impl Scanned {
    pub fn new(config: AppConfig, report: ScanReport) -> Self {
        let changes = sync::Changes::of(&config, &report);
        Self {
            config,
            report,
            changes,
        }
    }
}

/// What else the dashboard says of a player.
pub(super) struct PlayerNotes {
    pub podcasts: Option<PodcastNote>,
    pub plays: Vec<crate::likes::ScrobbleFile>,
}

impl PlayerNotes {
    pub fn read(config: &AppConfig, report: &ScanReport) -> Self {
        Self {
            podcasts: podcast_note(config, Some(report)),
            plays: crate::likes::list_scrobble_files(config),
        }
    }
}

/// Where a previewed sync or cleanup works, for the question after it.
pub(super) struct Target {
    /// The folder, and its volume.
    pub line: String,
    pub is_new: bool,
    /// Songs on the player now.
    pub songs: usize,
}

impl Target {
    pub fn of(config: &AppConfig, report: &ScanReport) -> Self {
        let scan = report.device_scans.get(&config.dest_drive());
        Self {
            line: config.target_line(),
            is_new: config.target_is_new(),
            songs: scan.map_or(0, |s| s.files.len()),
        }
    }
}

/// A sync to ask about.
pub(super) struct SyncPreview {
    pub logs: Vec<String>,
    pub scanned: Scanned,
    pub target: Target,
    /// The playlists the sync is to put on an iPod.
    pub playlists: Option<SyncPlaylists>,
    /// Why the sync that was said yes to stopped, when this asks again.
    pub stopped: Option<String>,
}

/// How a task that scanned ends.
impl TaskResult {
    pub fn scan(config: AppConfig, report: ScanReport) -> Self {
        let notes = PlayerNotes::read(&config, &report);
        Self::Scan(Scanned::new(config, report), notes)
    }

    /// `stopped` is why the sync that was said yes to asks again.
    pub fn sync_preview(config: AppConfig, preview: Preview, stopped: Option<String>) -> Self {
        let target = Target::of(&config, &preview.report);
        Self::SyncPreview(SyncPreview {
            logs: preview.logs,
            scanned: Scanned::new(config, preview.report),
            target,
            playlists: preview.playlists,
            stopped,
        })
    }

    pub fn cleanup_preview(logs: Vec<String>, config: AppConfig, report: ScanReport) -> Self {
        let target = Target::of(&config, &report);
        Self::CleanupPreview(logs, Scanned::new(config, report), target)
    }
}

/// Bytes of music on the player.
pub(super) fn music_held(config: &AppConfig, report: Option<&ScanReport>) -> u64 {
    report
        .and_then(|r| r.device_scans.get(&config.dest_drive()))
        .map_or(0, |s| s.total_size())
}

/// The player as the Podcasts screen needs to know it.
pub(super) fn podcast_player(config: &AppConfig, report: Option<&ScanReport>) -> Player {
    let music = report
        .and_then(|r| r.plan.as_ref())
        .map_or(0, source_planned_bytes);
    let budget = config.dest_budget_bytes(music_held(config, report));
    let space = crate::podcast::sync::space(config, budget);
    Player::of(config, space, music)
}

/// This player's podcasts in numbers; `None` when none are followed.
pub(super) fn podcast_note(config: &AppConfig, report: Option<&ScanReport>) -> Option<PodcastNote> {
    if !action_enabled(config, "podcasts") || Store::load().ok()?.podcasts.is_empty() {
        return None;
    }
    let screen = PodcastScreen::open(podcast_player(config, report)).ok()?;
    Some(PodcastNote::of(&screen))
}
