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
use super::scanned::{music_held, Scanned, Target};
use super::task::{TaskKind, TaskResult};
use super::{App, Screen};
use crate::storage;
use crate::sync::{self, CopyJob};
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
            let _ = config.refresh_drives();
            let podcasts = crate::podcast::sync::preview(&config, held, p);
            let report = sync::confirmed::scan(&mut config, p);
            let mut preview = sync::sync_library(&config, &report, true, p);
            preview.logs.splice(0..0, podcasts);
            if config.is_ipod() {
                preview.logs.insert(
                    0,
                    "iPod playlists (library, plus the services switched on under Settings ▸ Sync) are planned when the sync runs; tracks only new playlists add are not listed here.".into(),
                );
            }
            TaskResult::sync_preview(preview.logs, config, report)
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
    pub(super) fn finish_sync_preview(
        &mut self,
        logs: Vec<String>,
        scanned: Scanned,
        target: Target,
    ) {
        let held = target.files;
        let removing = scanned.report.stale_files.len();
        let planned = scanned.report.plan.is_some();
        self.confirm.removals = shown_removals(&scanned.report);
        self.apply_dest_report(scanned);
        self.show_notices();
        self.show_text("Sync preview — nothing written yet", logs);
        if !planned {
            return;
        }
        match large_removal(removing, held) {
            Some(pct) => {
                // the shrink confirm sits over the preview by reason
                self.do_plan();
                self.ask(
                    &format!("Remove {removing} of {held} files ({pct}% of the player's music)?"),
                    ConfirmAction::SyncLarge,
                );
                self.confirm.note = shrink_note(self.config.is_ipod());
            }
            None => self.ask("Run the real sync now?", ConfirmAction::Sync),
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
        let held = music_held(&self.config, self.report.as_ref());
        self.spawn(TaskKind::Sync, move |p| {
            let mut rain = |jobs: &[CopyJob]| {
                progress.lock().unwrap().copy_plan = Arc::new(rain::CopyPlan::from_jobs(jobs));
            };
            match confirmed::sync(&mut config, &shown, held, &mut rain, p) {
                Outcome::Done(logs) => TaskResult::Logs {
                    title: "Sync complete".into(),
                    logs,
                    rescan: true,
                },
                Outcome::Stopped(why) => TaskResult::Logs {
                    title: "Sync stopped".into(),
                    logs: vec![why, "Nothing was changed.".into()],
                    rescan: true,
                },
                Outcome::NotAsShown(NotAsShown(logs, report)) => {
                    TaskResult::sync_preview(logs, config, *report)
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
        self.show_text("Cleanup preview", logs);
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
                Ok(logs) => TaskResult::Logs {
                    title: "Cleanup complete".into(),
                    logs,
                    rescan: true,
                },
                Err(NotAsShown(logs, report)) => TaskResult::cleanup_preview(logs, config, *report),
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

/// Why an album on the player is no longer wanted there.
fn removal_reason(sel: &crate::selection::Selection, album: &str, chosen: bool) -> String {
    use crate::selection::Rule;
    let fold = storage::fold_rel(album);
    let artist = fold.split('/').next().unwrap_or("").to_string();
    for rule in &sel.exclude {
        match rule {
            Rule::Album { album } if storage::fold_rel(album) == fold => {
                return "excluded album".into()
            }
            Rule::Artist { artist: a } if storage::fold_rel(a) == artist => {
                return format!("excluded artist {a}")
            }
            Rule::Track { track, .. }
                if storage::fold_rel(track).starts_with(&format!("{fold}/")) =>
            {
                return "excluded track".into()
            }
            _ => {}
        }
    }
    if chosen {
        "not in any rule".into()
    } else {
        "no longer in the library".into()
    }
}

/// Group a plan's changes by why they happen: newly chosen, pulled in by
/// playlists, changed, no longer chosen, and what is kept or not copied.
pub(super) fn preview_from(
    diff: &sync::PlanDiff,
    why: &HashMap<String, String>,
    sel: &crate::selection::Selection,
) -> PreviewPage {
    let chosen = !sel.is_default();
    let mut groups = added_groups(diff, why, chosen);
    groups.extend(changed_group(diff));
    groups.extend(removed_group(diff, sel));
    groups.push(kept_group(diff, why, sel));
    PreviewPage {
        add: diff.add_files(),
        modify: diff.modified.iter().map(|a| a.add_files).sum(),
        remove: diff.remove_files(),
        groups,
    }
}

/// How many files of an album are wanted for each reason.
fn reasons_in(why: &HashMap<String, String>, album: &str) -> BTreeMap<String, usize> {
    let prefix = format!("{}/", storage::fold_rel(album));
    let mut reasons = BTreeMap::new();
    for (_, reason) in why.iter().filter(|(rel, _)| rel.starts_with(&prefix)) {
        *reasons.entry(reason.clone()).or_default() += 1;
    }
    reasons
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
    for album in &diff.added {
        let reasons = reasons_in(why, &album.name);
        if !reasons.is_empty() && reasons.keys().all(|r| r.contains("playlist “")) {
            let n = reasons.len() as u64;
            for (r, count) in &reasons {
                let e = pulled.entry(r.clone()).or_default();
                e.0 += (*count as u32).min(album.add_files);
                e.1 += 1;
                e.2 += album.add_bytes / n;
            }
            continue;
        }
        new_n += album.add_files;
        new_b += album.add_bytes;
        new_rows.push(PreviewRow {
            sign: "+",
            name: album.name.clone(),
            count: plural(album.add_files, "track"),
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

fn changed_group(diff: &sync::PlanDiff) -> Option<PreviewGroup> {
    if diff.modified.is_empty() {
        return None;
    }
    let files: u32 = diff.modified.iter().map(|a| a.add_files).sum();
    let rows: Vec<PreviewRow> = diff
        .modified
        .iter()
        .map(|a| PreviewRow {
            sign: "~",
            name: a.name.clone(),
            count: plural(a.add_files.max(a.remove_files), "track"),
            why: "changed in the library".into(),
        })
        .collect();
    Some(PreviewGroup {
        title: format!("Changed  ~{}", plural(files, "track")),
        color: YELLOW,
        rows: first_rows(rows, "album"),
    })
}

fn removed_group(diff: &sync::PlanDiff, sel: &crate::selection::Selection) -> Option<PreviewGroup> {
    if diff.removed.is_empty() {
        return None;
    }
    let chosen = !sel.is_default();
    let (n, b) = diff.removed.iter().fold((0u32, 0u64), |(n, b), a| {
        (n + a.remove_files, b + a.remove_bytes)
    });
    let rows: Vec<PreviewRow> = diff
        .removed
        .iter()
        .map(|a| PreviewRow {
            sign: "−",
            name: a.name.clone(),
            count: plural(a.remove_files, "track"),
            why: removal_reason(sel, &a.name, chosen),
        })
        .collect();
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
        use crate::sync::{AlbumChange, PlanDiff};
        let album = |name: &str, add: u32, rm: u32| AlbumChange {
            name: name.into(),
            add_files: add,
            remove_files: rm,
            add_bytes: add as u64 * 1000,
            remove_bytes: rm as u64 * 1000,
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
        for i in 0..23 {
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
        assert_eq!((page.add, page.remove), (25, 41));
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
