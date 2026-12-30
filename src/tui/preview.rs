//! What a sync would change, grouped by why.

use super::confirm::{large_removal, shown_removals, ConfirmAction};
use crate::rain;
use crate::sync::confirmed::{self, NotAsShown, Outcome};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::dashboard::player_kind_label;
use super::drives::Places;
use super::podcasts::PodcastNote;
use super::scanned::{music_held, Scanned, SyncPreview, Target};
use super::task::{TaskKind, TaskResult};
use super::text::preview_order;
use super::{App, Screen};
use crate::storage;
use crate::sync::{self, AlbumChange, CopyJob, RemovedFile};
use crate::ui::text::{pad, pad_left};
use crate::ui::theme::{bold, fg, AMBER, GREEN, LINE, MUTED, RED, YELLOW};
use crate::ui::widgets;
use crate::util::format::{self, plural};

/// What `App::changes` was made from: the report, plus the config fields
/// `sync::Changes::of` reads.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ChangesKey {
    pub(super) report_gen: u64,
    pub(super) places: Places,
    keep_existing: bool,
}

impl App {
    pub(super) fn changes_key(&self) -> ChangesKey {
        ChangesKey {
            report_gen: self.caches.report_gen,
            places: Places::of(&self.config),
            keep_existing: self.config.keep_existing(),
        }
    }

    /// What a sync by the current report would change, made anew only when a
    /// setting it depends on is another than when it was made.
    pub(super) fn changes(&self) -> Option<Arc<sync::Changes>> {
        let report = self.report.as_ref()?;
        let key = self.changes_key();
        let mut cache = self.caches.changes.lock().unwrap();
        if let Some((k, changes)) = cache.as_ref() {
            if *k == key {
                return Some(Arc::clone(changes));
            }
        }
        crate::trace::mark("tui.changes_cache_miss");
        let changes = Arc::new(sync::Changes::of(&self.config, report));
        *cache = Some((key, Arc::clone(&changes)));
        Some(changes)
    }

    pub(super) fn preview_page(&self) -> Option<PreviewPage> {
        let report = self.report.as_ref()?;
        let changes = self.changes()?;
        let no_why = HashMap::new();
        let why = report.plan.as_ref().map(|p| &p.why).unwrap_or(&no_why);
        let mut page = preview_from(&changes.diff, why, &self.config.selection());
        // last of the groups made there: what is kept or not copied
        if let Some(kept) = page.groups.last_mut() {
            let lines = sync::doubles_note(&report.doubles).into_iter();
            kept.rows.extend(lines.map(|l| PreviewRow::note("·", l)));
        }
        page.groups
            .extend(self.podcast_note.as_ref().and_then(PodcastNote::group));
        Some(page)
    }

    pub(super) fn do_sync(&mut self) {
        if self.report.is_none() {
            self.toast = "no scan data — press r".into();
            return;
        }
        let mut config = self.config.clone();
        let held = music_held(&self.config, self.report.as_ref());
        self.spawn(TaskKind::SyncPreview, move |p| {
            let preview = confirmed::preview(&mut config, held, p);
            TaskResult::sync_preview(config, preview, None)
        });
    }

    pub(super) fn do_cleanup(&mut self) {
        if self.report.is_none() {
            self.toast = "no scan data — press r".into();
            return;
        }
        let mut config = self.config.clone();
        self.spawn(TaskKind::CleanupPreview, move |p| {
            let report = sync::confirmed::scan(&mut config, p);
            let preview = sync::cleanup_stale(&config, &report, true, p);
            TaskResult::cleanup_preview(preview.logs, config, report)
        });
    }

    /// A new plan for a changed choice of music. Only the selection changed,
    /// so the library and player are read from the catalog, not walked again
    /// (a library walk is tens of seconds on a large or network library).
    /// Sync still walks both before it copies.
    pub(super) fn replan(&mut self) {
        self.plan_shown = true;
        let config = self.config.clone();
        self.spawn("Updating plan", move |p| {
            let report = sync::build_scan_report(&config, sync::ScanOpts::CATALOG, p);
            TaskResult::scan(config, report)
        });
    }

    /// `r`: walk the library and player again, then plan.
    pub(super) fn refresh_plan(&mut self) {
        self.plan_shown = true;
        let mut config = self.config.clone();
        self.spawn("Refreshing plan", move |p| {
            let report = sync::confirmed::scan(&mut config, p);
            TaskResult::scan(config, report)
        });
    }

    pub(super) fn do_plan(&mut self) {
        self.plan_shown = true;
        if self.report.is_none() {
            self.toast = "no scan data — press r".into();
            return;
        }
        self.preview = self.preview_page();
        self.preview_scroll = 0;
        self.screen = Screen::Preview;
    }

    pub(super) fn rebuild_preview(&mut self) {
        if self.preview.is_some() && self.report.is_some() {
            self.preview = self.preview_page();
        }
    }

    pub(super) fn handle_preview(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.preview_scroll = self.preview_scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.preview_scroll = self.preview_scroll.saturating_add(1)
            }
            KeyCode::Char('1') => self.dispatch("sync"),
            KeyCode::Char('r') => self.refresh_plan(),
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter | KeyCode::Backspace => {
                self.preview = None;
                self.screen = Screen::Dashboard;
            }
            _ => {}
        }
    }

    /// Asks for a yes to what a sync would do.
    pub(super) fn finish_sync_preview(&mut self, preview: SyncPreview) {
        let SyncPreview {
            logs,
            scanned,
            target,
            playlists,
            stopped,
        } = preview;
        let held = target.songs;
        let removing = scanned.changes.diff.remove_songs();
        let planned = scanned.report.plan.is_some();
        self.confirm.removals = shown_removals(&scanned.report);
        self.confirm.sync_playlists = playlists;
        self.apply_dest_report(scanned);
        self.show_notices();
        let title = match stopped {
            None => "Sync preview — nothing written yet",
            Some(_) => "Sync stopped — the new preview",
        };
        self.show_text(title, preview_order(logs));
        // no plan, or nowhere to carry it out: the page says why
        if !planned || self.config.target_refusal().is_some() {
            return;
        }
        match large_removal(removing, held) {
            Some(pct) => {
                // the shrink confirm sits over the preview by reason
                self.do_plan();
                self.ask(
                    &format!("Remove {removing} of {held} songs ({pct}% of the player's music)?"),
                    ConfirmAction::SyncLarge,
                );
                self.confirm.note = shrink_note(self.config.is_ipod());
            }
            None => {
                let question = match stopped {
                    None => "Run the real sync now?",
                    Some(_) => "Sync with these removals too?",
                };
                self.ask(question, ConfirmAction::Sync);
            }
        }
        if let Some(why) = stopped {
            self.confirm.note = format!("{why} {}", self.confirm.note);
        }
        if target.is_new {
            let first = format!("First sync to {}.", target.line);
            self.confirm.note = format!("{first} {}", self.confirm.note);
        }
    }

    /// The sync said yes to.
    pub(super) fn start_sync(&mut self) {
        let mut config = self.config.clone();
        // an iPod's likes (5-star ratings) ride along in the same iTunesDB write
        self.likes.forget();
        let progress = Arc::clone(&self.progress);
        let shown = Arc::clone(&self.confirm.removals);
        let playlists = self.confirm.sync_playlists.take();
        let held = music_held(&self.config, self.report.as_ref());
        self.spawn(TaskKind::Sync, move |p| {
            let mut rain = |jobs: &[CopyJob]| {
                progress.lock().unwrap().copy_plan = Arc::new(rain::CopyPlan::from_jobs(jobs));
            };
            match confirmed::sync(&mut config, &shown, playlists, held, &mut rain, p) {
                Outcome::Done(logs) => TaskResult::Logs {
                    title: "Sync complete".into(),
                    logs,
                    rescan: true,
                },
                Outcome::CutOff(logs) => TaskResult::Logs {
                    title: "Sync stopped".into(),
                    logs,
                    rescan: true,
                },
                Outcome::Stopped(why) => TaskResult::Logs {
                    title: "Sync stopped".into(),
                    logs: vec![why, "Nothing was changed.".into()],
                    rescan: true,
                },
                Outcome::NotAsShown(now) => {
                    TaskResult::sync_preview(config, *now.preview, Some(now.why))
                }
            }
        });
    }

    pub(super) fn finish_cleanup_preview(
        &mut self,
        logs: Vec<String>,
        scanned: Scanned,
        target: Target,
    ) {
        let report = &scanned.report;
        let blocked = report.plan.is_none().then(|| report.blocked.clone());
        self.confirm.removals = shown_removals(report);
        self.apply_dest_report(scanned);
        if let Some(why) = blocked {
            self.show_text("Cleanup preview", vec![why, "Nothing was changed.".into()]);
            return;
        }
        let over_wifi = self.config.settings.wifi_route().is_some();
        let refused = self.config.target_refusal().filter(|_| over_wifi);
        let mut rows = preview_order(logs);
        if let Some(why) = &refused {
            rows.insert(0, format!("A cleanup would stop here: {why}"));
        }
        self.show_text("Cleanup preview", rows);
        if refused.is_some() {
            return;
        }
        self.ask(
            "Delete the stale files listed above?",
            ConfirmAction::Cleanup,
        );
        self.confirm.note = format!("They are in {}.", target.line);
    }

    pub(super) fn start_cleanup(&mut self) {
        let mut config = self.config.clone();
        let shown = Arc::clone(&self.confirm.removals);
        self.spawn(TaskKind::Cleanup, move |p| {
            match confirmed::cleanup(&mut config, &shown, p) {
                Ok(done) => TaskResult::Logs {
                    title: match done.stopped {
                        true => "Cleanup stopped".into(),
                        false => "Cleanup complete".into(),
                    },
                    logs: done.logs,
                    rescan: true,
                },
                Err(NotAsShown { preview, .. }) => {
                    TaskResult::cleanup_preview(preview.logs, config, preview.report)
                }
            }
        });
    }
}

/// The Preview screen: what a sync would change, grouped by why.
#[derive(Clone, Debug, Default)]
pub(super) struct PreviewPage {
    pub(super) add: u32,
    modify: u32,
    pub(super) remove: u32,
    groups: Vec<PreviewGroup>,
}

#[derive(Clone, Debug)]
pub(super) struct PreviewGroup {
    pub(super) title: String,
    pub(super) color: Color,
    pub(super) rows: Vec<PreviewRow>,
}

#[derive(Clone, Debug)]
pub(super) struct PreviewRow {
    pub(super) sign: &'static str,
    pub(super) name: String,
    pub(super) count: String,
    pub(super) why: String,
}

impl PreviewRow {
    /// A row of words, with no count or reason.
    fn note(sign: &'static str, name: String) -> Self {
        Self {
            sign,
            name,
            count: String::new(),
            why: String::new(),
        }
    }
}

/// Rows a Preview group lists before "… N more".
pub(super) const PREVIEW_ROWS: usize = 8;

/// Why the chosen files in an album are on the player, in a few words.
fn reason_label(reasons: &BTreeMap<String, usize>, chosen: bool) -> String {
    let own: Vec<(&String, &usize)> = reasons
        .iter()
        .filter(|(r, _)| !r.contains("playlist “"))
        .collect();
    match own.as_slice() {
        [] if chosen => "chosen".into(),
        [] => "new in the library".into(),
        [(r, _)] => (*r).clone(),
        many if many.iter().all(|(r, _)| r.starts_with("track ")) => {
            format!(
                "{} track rules",
                many.iter().map(|(_, n)| **n).sum::<usize>()
            )
        }
        [(r, _), rest @ ..] => format!("{r} + {} more rules", rest.len()),
    }
}

/// Why a song on the player is no longer wanted there.
fn removal_reason(sel: &crate::selection::Selection, song: &RemovedFile, chosen: bool) -> String {
    use crate::selection::Rule;
    let fold = storage::fold_rel(&song.rel);
    let under = |folder: &str| {
        let rest = fold.strip_prefix(&storage::fold_rel(folder));
        rest.is_some_and(|rest| rest.starts_with('/'))
    };
    for rule in &sel.exclude {
        match rule {
            Rule::Album { album } if under(album) => return "excluded album".into(),
            Rule::Artist { artist } if under(artist) => return format!("excluded artist {artist}"),
            Rule::Track { track, .. } if storage::fold_rel(track) == fold => {
                return "excluded track".into()
            }
            _ => {}
        }
    }
    let named = |rule: &Rule| match rule {
        Rule::Album { album } => under(album),
        Rule::Artist { artist } => under(artist),
        Rule::Track { track, .. } => storage::fold_rel(track) == fold,
        Rule::Playlist { .. } => false,
    };
    if !song.in_library {
        "no longer in the library".into()
    } else if chosen && !sel.include.iter().any(named) {
        "not in any rule".into()
    } else {
        // wanted, and still left out of the plan
        "over the size limit".into()
    }
}

/// Group a plan's changes by why they happen: newly chosen, pulled in by
/// playlists, changed, no longer chosen, and what is kept or not copied. Each
/// file is in one group, so the counts in their titles add up to the page's.
pub(super) fn preview_from(
    diff: &sync::PlanDiff,
    why: &HashMap<String, String>,
    sel: &crate::selection::Selection,
) -> PreviewPage {
    let chosen = !sel.is_default();
    let mut groups = added_groups(diff, why, chosen);
    groups.extend(changed_group(diff));
    groups.extend(companion_group(diff));
    groups.extend(removed_group(diff, sel));
    groups.extend(leftover_group(diff));
    groups.push(kept_group(diff, why, sel));
    PreviewPage {
        add: diff.folders().map(|a| a.added.len() as u32).sum(),
        modify: diff.folders().map(|a| a.replaced.len() as u32).sum(),
        remove: diff.remove_files(),
        groups,
    }
}

/// The folders with a change that `files` picks, by name.
fn folders_with<'a, T>(
    diff: &'a sync::PlanDiff,
    files: impl Fn(&'a AlbumChange) -> Vec<&'a T>,
) -> Vec<(&'a str, Vec<&'a T>)> {
    let mut folders: Vec<(&str, Vec<&T>)> = diff
        .folders()
        .map(|a| (a.name.as_str(), files(a)))
        .filter(|(_, files)| !files.is_empty())
        .collect();
    folders.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    folders
}

/// The first rows, and how many more `what` there are.
fn first_rows(mut rows: Vec<PreviewRow>, what: &str) -> Vec<PreviewRow> {
    let total = rows.len();
    if total > PREVIEW_ROWS {
        rows.truncate(PREVIEW_ROWS);
        let more = plural(total - PREVIEW_ROWS, &format!("more {what}"));
        rows.push(PreviewRow::note("…", more));
    }
    rows
}

/// Albums chosen or new, and those that only a playlist asks for.
fn added_groups(
    diff: &sync::PlanDiff,
    why: &HashMap<String, String>,
    chosen: bool,
) -> Vec<PreviewGroup> {
    let mut groups = Vec::new();
    let (mut new_rows, mut new_n, mut new_b) = (Vec::new(), 0u32, 0u64);
    // playlist -> (tracks, albums, bytes)
    let mut pulled: BTreeMap<String, (u32, u32, u64)> = BTreeMap::new();
    for (name, files) in folders_with(diff, |a| a.added.iter().filter(|f| f.music).collect()) {
        let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
        let mut playlist_only = true;
        for file in &files {
            let reason = why.get(&storage::fold_rel(&file.rel));
            playlist_only &= reason.is_some_and(|r| r.contains("playlist “"));
            if let Some(reason) = reason {
                *reasons.entry(reason.clone()).or_default() += 1;
            }
        }
        if playlist_only {
            for r in reasons.keys() {
                pulled.entry(r.clone()).or_default().1 += 1;
            }
            for file in files {
                let e = pulled.entry(why[&storage::fold_rel(&file.rel)].clone());
                let e = e.or_default();
                e.0 += 1;
                e.2 += file.bytes;
            }
            continue;
        }
        new_n += files.len() as u32;
        new_b += files.iter().map(|f| f.bytes).sum::<u64>();
        new_rows.push(PreviewRow {
            sign: "+",
            name: name.to_string(),
            count: plural(files.len(), "track"),
            why: reason_label(&reasons, chosen),
        });
    }
    if !new_rows.is_empty() {
        groups.push(PreviewGroup {
            title: format!(
                "{}  +{} · {}",
                if chosen { "Newly chosen" } else { "Added" },
                plural(new_n, "track"),
                format::human_size(new_b)
            ),
            color: AMBER,
            rows: first_rows(new_rows, "albums"),
        });
    }
    if !pulled.is_empty() {
        let (n, b) = pulled
            .values()
            .fold((0u32, 0u64), |(n, b), v| (n + v.0, b + v.2));
        let rows: Vec<PreviewRow> = pulled
            .iter()
            .map(|(r, (t, a, _))| PreviewRow {
                sign: "+",
                name: format!("{} for {r}", plural(*t, "track")),
                count: String::new(),
                why: format!("from {} not chosen", plural(*a, "album")),
            })
            .collect();
        groups.push(PreviewGroup {
            title: format!(
                "Pulled in by playlists  +{} · {}",
                plural(n, "track"),
                format::human_size(b)
            ),
            color: AMBER,
            rows: first_rows(rows, "playlist"),
        });
    }
    groups
}

/// New versions of songs already on the player.
fn changed_group(diff: &sync::PlanDiff) -> Option<PreviewGroup> {
    let folders = folders_with(diff, |a| a.replaced.iter().filter(|f| f.music).collect());
    if folders.is_empty() {
        return None;
    }
    let files: usize = folders.iter().map(|(_, files)| files.len()).sum();
    let rows: Vec<PreviewRow> = folders
        .iter()
        .map(|(name, files)| PreviewRow {
            sign: "~",
            name: name.to_string(),
            count: plural(files.len(), "track"),
            why: "changed in the library".into(),
        })
        .collect();
    Some(PreviewGroup {
        title: format!("Changed  ~{}", plural(files, "track")),
        color: YELLOW,
        rows: first_rows(rows, "album"),
    })
}

/// The pictures and `.nfo` files that go on with the music (Walkman).
fn companion_group(diff: &sync::PlanDiff) -> Option<PreviewGroup> {
    let count = |files: fn(&AlbumChange) -> &Vec<sync::NewFile>| {
        let files = diff.folders().flat_map(files).filter(|f| !f.music);
        files.fold((0usize, 0u64), |(n, b), f| (n + 1, b + f.bytes))
    };
    let (added, changed) = (count(|a| &a.added), count(|a| &a.replaced));
    let rows: Vec<PreviewRow> = [
        ("+", "new", added),
        ("~", "changed in the library", changed),
    ]
    .into_iter()
    .filter(|(_, _, (n, _))| *n > 0)
    .map(|(sign, why, (n, _))| PreviewRow {
        sign,
        name: "artist and album pictures, .nfo files".into(),
        count: plural(n, "file"),
        why: why.into(),
    })
    .collect();
    (!rows.is_empty()).then(|| PreviewGroup {
        title: format!(
            "Pictures and info files  {} · {}",
            plural(added.0 + changed.0, "file"),
            format::human_size(added.1 + changed.1)
        ),
        color: AMBER,
        rows,
    })
}

/// The songs that come off, also those of a folder that keeps others: a row
/// for each reason in a folder.
fn removed_group(diff: &sync::PlanDiff, sel: &crate::selection::Selection) -> Option<PreviewGroup> {
    let chosen = !sel.is_default();
    let (mut n, mut b) = (0usize, 0u64);
    let mut rows = Vec::new();
    for (name, songs) in folders_with(diff, |a| a.removed.iter().filter(|f| f.music).collect()) {
        n += songs.len();
        b += songs.iter().map(|f| f.bytes).sum::<u64>();
        let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
        for song in songs {
            *reasons
                .entry(removal_reason(sel, song, chosen))
                .or_default() += 1;
        }
        rows.extend(reasons.into_iter().map(|(why, songs)| PreviewRow {
            sign: "−",
            name: name.to_string(),
            count: plural(songs, "track"),
            why,
        }));
    }
    if rows.is_empty() {
        return None;
    }
    Some(PreviewGroup {
        title: format!(
            "{}  −{} · {}",
            if chosen {
                "No longer chosen"
            } else {
                "Removed"
            },
            plural(n, "track"),
            format::human_size(b)
        ),
        color: RED,
        rows: first_rows(rows, "album"),
    })
}

/// Files a sync clears out that are not songs. A Mac leaves a hidden `._` file
/// beside each song it copies, so there can be as many as there are songs.
fn leftover_group(diff: &sync::PlanDiff) -> Option<PreviewGroup> {
    let (mut hidden, mut other) = (0usize, 0usize);
    for file in diff.folders().flat_map(|a| &a.removed).filter(|f| !f.music) {
        let name = file.rel.rsplit(['/', '\\']).next().unwrap_or(&file.rel);
        *(if name.starts_with("._") {
            &mut hidden
        } else {
            &mut other
        }) += 1;
    }
    let rows: Vec<PreviewRow> = [
        ("hidden files a Mac made (._…)", hidden),
        ("cover art and other files", other),
    ]
    .into_iter()
    .filter(|(_, n)| *n > 0)
    .map(|(name, n)| PreviewRow {
        sign: "−",
        name: name.into(),
        count: plural(n, "file"),
        why: "not music".into(),
    })
    .collect();
    (!rows.is_empty()).then(|| PreviewGroup {
        title: format!("Left over  −{}", plural(hidden + other, "file")),
        color: RED,
        rows,
    })
}

/// What is kept, and rules that bring nothing.
fn kept_group(
    diff: &sync::PlanDiff,
    why: &HashMap<String, String>,
    sel: &crate::selection::Selection,
) -> PreviewGroup {
    let mut kept = Vec::new();
    if !sel.is_default() {
        for rule in &sel.include {
            let d = rule.describe();
            if !why.values().any(|w| *w == d) {
                kept.push(PreviewRow::note("·", format!("rule chooses nothing: {d}")));
            }
        }
    }
    kept.push(PreviewRow::note(
        "·",
        format!(
            "{} already on the player stay as they are ({})",
            plural(diff.unchanged, "file"),
            format::human_size(diff.unchanged_bytes)
        ),
    ));
    if diff.moved > 0 {
        kept.push(PreviewRow::note(
            "·",
            format!(
                "{} moved or renamed in the library: renamed on the player, not copied again",
                plural(diff.moved, "track")
            ),
        ));
    }
    PreviewGroup {
        title: "Kept / not copied".into(),
        color: MUTED,
        rows: kept,
    }
}

/// The shrink confirm's explanation.
pub(super) fn shrink_note(ipod: bool) -> String {
    let what = if ipod {
        "The files and their iTunesDB entries are removed from the iPod"
    } else {
        "The files are removed from the player"
    };
    format!("Your choice for this player drops more than 10% of what's on it. {what}; your library is not touched, and ListenBrainz keeps your play counts.")
}

pub(super) fn draw_preview(frame: &mut Frame, area: Rect, app: &App) {
    let rows = widgets::page(area);
    let Some(page) = &app.preview else { return };
    let counts = Line::from(vec![
        Span::styled(format!("+{} add", page.add), fg(GREEN)),
        Span::raw("   "),
        Span::styled(format!("~{} modify", page.modify), fg(YELLOW)),
        Span::raw("   "),
        Span::styled(format!("−{} remove ", page.remove), fg(RED)),
    ]);
    let title = widgets::page_title("Preview", &player_kind_label(app));
    widgets::ends(frame, rows[0], title, counts);

    // the groups, one panel each; ↑↓ scrolls by group
    let body = rows[2];
    let width = body.width.saturating_sub(4) as usize;
    let w_name = (width * 45 / 100).max(20);
    let w_count = 12;
    let mut y = body.y;
    let first = app.preview_scroll.min(page.groups.len().saturating_sub(1));
    for group in page.groups.iter().skip(first) {
        let left = body.y + body.height - y;
        if left < 3 {
            break;
        }
        let h = (group.rows.len() as u16 + 2).min(left);
        let lines: Vec<Line> = group
            .rows
            .iter()
            .map(|r| {
                let sign_color = match r.sign {
                    "+" => GREEN,
                    "−" => RED,
                    "~" => YELLOW,
                    _ => MUTED,
                };
                let muted = matches!(r.sign, "·" | "…");
                let name_style = if muted { fg(MUTED) } else { Style::default() };
                let name = if r.why.is_empty() && r.count.is_empty() {
                    r.name.clone()
                } else {
                    pad(&r.name, w_name)
                };
                Line::from(vec![
                    Span::styled(format!("{} ", r.sign), bold(sign_color)),
                    Span::styled(name, name_style),
                    Span::styled(
                        match r.count.as_str() {
                            "" => "  ".into(),
                            count => pad_left(count, w_count) + "   ",
                        },
                        fg(MUTED),
                    ),
                    Span::styled(r.why.clone(), fg(MUTED)),
                ])
            })
            .collect();
        let block = widgets::panel("", LINE).title(Span::styled(
            format!(" {} ", group.title),
            bold(group.color),
        ));
        frame.render_widget(
            Paragraph::new(lines).block(block),
            Rect {
                y,
                height: h,
                ..body
            },
        );
        y += h;
    }
    let mut keys = vec![
        ("1", "sync"),
        ("r", "refresh"),
        ("↑↓", "scroll"),
        ("esc", "back to the menu"),
    ];
    if first + 1 >= page.groups.len() {
        keys.retain(|k| k.0 != "↑↓");
    }
    widgets::footer(frame, rows[3], &keys, &app.toast);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::testing::found;

    #[test]
    fn preview_groups_changes_by_why() {
        use crate::selection::{Mode, Rule, Selection};
        use crate::sync::{NewFile, PlanDiff};
        let album = |name: &str, add: u32, rm: u32| AlbumChange {
            name: name.into(),
            added: (1..=add)
                .map(|i| NewFile {
                    music: true,
                    rel: format!("{name}/{i}.flac"),
                    bytes: 1000,
                })
                .collect(),
            removed: (1..=rm)
                .map(|i| RemovedFile {
                    rel: format!("{name}/{i}.flac"),
                    bytes: 1000,
                    music: true,
                    in_library: true,
                })
                .collect(),
            ..AlbumChange::default()
        };
        let diff = PlanDiff {
            added: vec![
                album("Boards of Canada/Geogaddi", 23, 0),
                album("Massive Attack/Mezzanine", 2, 0),
            ],
            removed: vec![
                album("Aphex Twin/Drukqs", 0, 30),
                album("Radiohead/Amnesiac", 0, 11),
            ],
            unchanged: 100,
            ..PlanDiff::default()
        };
        let mut why = std::collections::HashMap::new();
        for i in 1..=23 {
            why.insert(
                format!("boards of canada/geogaddi/{i}.flac"),
                "artist Boards of Canada".to_string(),
            );
        }
        why.insert(
            "massive attack/mezzanine/1.flac".into(),
            "library playlist “Late”".into(),
        );
        why.insert(
            "massive attack/mezzanine/2.flac".into(),
            "library playlist “Late”".into(),
        );
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![
                Rule::Artist {
                    artist: "Boards of Canada".into(),
                },
                Rule::Album {
                    album: "Gone/Away".into(),
                },
            ],
            exclude: vec![Rule::Album {
                album: "Radiohead/Amnesiac".into(),
            }],
            ..Selection::default()
        };
        let page = preview_from(&diff, &why, &sel);
        let titles: Vec<&str> = page.groups.iter().map(|g| g.title.as_str()).collect();
        assert!(
            titles[0].starts_with("Newly chosen  +23 tracks"),
            "{titles:?}"
        );
        assert!(
            titles[1].starts_with("Pulled in by playlists  +2 tracks"),
            "{titles:?}"
        );
        assert!(
            titles[2].starts_with("No longer chosen  −41 tracks"),
            "{titles:?}"
        );
        assert_eq!(titles[3], "Kept / not copied");
        assert_eq!(page.groups[0].rows[0].why, "artist Boards of Canada");
        assert_eq!(
            page.groups[1].rows[0].name,
            "2 tracks for library playlist “Late”"
        );
        assert_eq!(page.groups[1].rows[0].why, "from 1 album not chosen");
        let gone: Vec<&str> = page.groups[2].rows.iter().map(|r| r.why.as_str()).collect();
        assert_eq!(gone, ["not in any rule", "excluded album"]);
        assert!(
            page.groups[3].rows[0].name.contains("album Gone/Away"),
            "a rule that chooses nothing is listed"
        );
        assert_eq!((page.add, page.modify, page.remove), (25, 0, 41));
        assert_eq!(shown(&page), (25, 0, 41));
    }

    #[test]
    fn a_folder_that_keeps_some_tracks_shows_the_ones_it_loses() {
        use crate::selection::{Mode, Rule, Selection};
        use crate::sync::{classify_plan_diff, CopyOp, DeviceScan, FileEntry, LibraryPlan};
        let entry = |rel: &str| FileEntry {
            rel_path: rel.into(),
            size: 10,
            ..FileEntry::default()
        };
        // Band keeps OK/1, gets OK/2 and a new version of OK/3, and loses the rest:
        // OK/4 is chosen but did not fit
        let chosen = ["Band/OK/1.mp3", "Band/OK/2.mp3", "Band/OK/3.mp3"];
        let library = [
            &chosen[..],
            &["Band/OK/4.mp3", "Band/Out/1.mp3", "Band/Other/1.mp3"],
        ]
        .concat();
        let plan = LibraryPlan {
            source_files: HashMap::from([(
                "Band".to_string(),
                library.iter().map(|rel| entry(rel)).collect(),
            )]),
            extra_files: chosen.iter().map(|rel| entry(rel)).collect(),
            why: chosen
                .iter()
                .map(|rel| (storage::fold_rel(rel), "album Band/OK".to_string()))
                .collect(),
            ..LibraryPlan::default()
        };
        let on_player = [
            "Band/OK/1.mp3",
            "Band/OK/3.mp3",
            "Band/OK/4.mp3",
            "Band/Out/1.mp3",
            "Band/Other/1.mp3",
            "Band/Deleted/1.mp3",
            "Band/Deleted/2.mp3",
        ];
        let scan = DeviceScan {
            files: on_player
                .iter()
                .map(|rel| (storage::fold_rel(rel), (5, 0.0)))
                .collect(),
            artist_files: HashMap::from([(
                "Band".to_string(),
                on_player.iter().map(|rel| rel.to_string()).collect(),
            )]),
            ..DeviceScan::default()
        };
        let mut stale: Vec<String> = on_player[2..].iter().map(|rel| rel.to_string()).collect();
        stale.push("Band/OK/._1.mp3".into());
        let job = |rel: &str, op| CopyJob {
            rel_path: rel.into(),
            transfer_bytes: 10,
            op,
            ..CopyJob::default()
        };
        let jobs = [
            job("Band/OK/2.mp3", CopyOp::Add),
            job("Band/OK/3.mp3", CopyOp::Replace),
        ];
        let sel = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Album {
                album: "Band/OK".into(),
            }],
            exclude: vec![Rule::Album {
                album: "Band/Out".into(),
            }],
            ..Selection::default()
        };
        let diff = classify_plan_diff(
            Some(&plan),
            Some(&scan),
            "/w",
            &jobs,
            &stale,
            &HashMap::new(),
        );
        let page = preview_from(&diff, &plan.why, &sel);

        assert_eq!((page.add, page.modify, page.remove), (1, 1, 6));
        assert_eq!(shown(&page), (1, 1, 6), "{:#?}", page.groups);
        let rows = |title: &str| -> Vec<(&str, &str)> {
            let group = page.groups.iter().find(|g| g.title.starts_with(title));
            let rows = &group
                .unwrap_or_else(|| panic!("{title}: {:#?}", page.groups))
                .rows;
            rows.iter()
                .map(|r| (r.count.as_str(), r.why.as_str()))
                .collect()
        };
        assert_eq!(rows("Newly chosen"), [("1 track", "album Band/OK")]);
        assert_eq!(rows("Changed"), [("1 track", "changed in the library")]);
        assert_eq!(
            rows("No longer chosen"),
            [
                ("1 track", "excluded album"),
                ("2 tracks", "no longer in the library"),
                ("1 track", "not in any rule"),
                ("1 track", "over the size limit"),
            ]
        );
        assert_eq!(rows("Left over"), [("1 file", "not music")]);
    }

    /// The files the group titles say are added, modified and removed.
    fn shown(page: &PreviewPage) -> (u32, u32, u32) {
        let sum = |sign: char| {
            let counts = page.groups.iter().filter_map(|g| {
                let (_, rest) = g.title.split_once(&format!("  {sign}"))?;
                rest.split(' ').next()?.parse::<u32>().ok()
            });
            counts.sum()
        };
        (sum('+'), sum('~'), sum('−'))
    }

    #[test]
    fn pictures_are_not_counted_as_tracks() {
        let file = |rel: &str, music| sync::NewFile {
            rel: rel.into(),
            bytes: 10,
            music,
        };
        let diff = sync::PlanDiff {
            added: vec![AlbumChange {
                name: "A".into(),
                added: vec![file("A/B/1.mp3", true), file("A/B/cover.jpg", false)],
                replaced: vec![file("A/artist.nfo", false)],
                ..AlbumChange::default()
            }],
            ..sync::PlanDiff::default()
        };
        // a song that is there only for a playlist still reads as that
        let why = HashMap::from([(storage::fold_rel("A/B/1.mp3"), "playlist “Mix”".to_string())]);
        let page = preview_from(&diff, &why, &crate::selection::Selection::default());
        let titles: Vec<&str> = page.groups.iter().map(|g| g.title.as_str()).collect();
        assert!(
            titles[0].starts_with("Pulled in by playlists  +1 track"),
            "{titles:?}"
        );
        assert!(
            titles[1].starts_with("Pictures and info files  2 files"),
            "{titles:?}"
        );
        assert_eq!((page.add, page.modify), (2, 1));
    }

    #[test]
    fn songs_in_both_music_folders_are_listed() {
        let mut app = App::new();
        let report = crate::sync::ScanReport {
            plan: Some(crate::sync::LibraryPlan::default()),
            doubles: vec!["Keep/Album/1.mp3".into()],
            ..Default::default()
        };
        app.set_report(found(&app.config, report));
        let page = app.preview_page().unwrap();
        let mut rows = page.groups.iter().flat_map(|g| &g.rows);
        assert!(rows.any(|r| r.name.contains("Keep/Album/1.mp3")));
    }

    #[test]
    fn changes_are_made_once_per_report_and_config() {
        use std::sync::Arc;
        let mut app = App::new();
        assert!(app.changes().is_none());
        let report = || crate::sync::ScanReport {
            plan: Some(crate::sync::LibraryPlan::default()),
            ..Default::default()
        };
        app.set_report(found(&app.config, report()));
        let a = app.changes().unwrap();
        // drawing again reuses them
        assert!(Arc::ptr_eq(&a, &app.changes().unwrap()));
        // a new report brings its own
        app.set_report(found(&app.config, report()));
        let b = app.changes().unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        // and a config change they depend on makes them anew
        app.config.settings.source_dir = "/elsewhere".into();
        assert!(!Arc::ptr_eq(&b, &app.changes().unwrap()));
        app.set_report(None);
        assert!(app.changes().is_none());
    }
}
