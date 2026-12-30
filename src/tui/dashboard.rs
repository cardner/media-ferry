//! The first screen: the player and its space, what a sync would change, and
//! the menu.

use crate::player::PlayerKind;
use crate::settings::{Account, Job, PromptKind, SettingId};
use crossterm::event::KeyCode;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Padding, Paragraph};
use ratatui::Frame;

use super::likes_screen::likes_summary_lines;
use super::updates::update_line;
use super::App;
use crate::badge;
use crate::catalog;
use crate::sprites;
use crate::storage;
use crate::sync::{self, AppConfig, ScanReport};
use crate::ui::theme::{
    self, bold, fg, AMBER, FAINT, GREEN, GROUP, LINE, MUTED, RED, TEXT, YELLOW,
};
use crate::ui::widgets::{self, keycap, share};
use crate::util::clock;
use crate::util::format::{self, plural};

/// The dashboard menu, grouped by task: (key, label, action, group). Services
/// (ListenBrainz, AudioMuse, Navidrome, MusicBee) are set up under Accounts and
/// feed these tasks; the menu names what is done, not who does it.
const ACTIONS: &[(&str, &str, &str, &str)] = &[
    ("1", "Sync library to the player", "sync", "Sync"),
    ("2", "Preview (added / modified / removed)", "plan", "Sync"),
    ("4", "Choose music for this player", "choose", "Sync"),
    ("7", "Podcasts for this player", "podcasts", "Sync"),
    ("r", "Refresh the preview", "refresh", "Sync"),
    ("3", "Playlists (view and pull)", "playlists", "Playlists"),
    ("5", "Likes", "likes", "Likes & plays"),
    ("6", "Upload scrobbles", "scrobbles", "Likes & plays"),
    ("d", "Choose player", "devices", "Player"),
    ("e", "Eject the player", "eject", "Player"),
    ("w", "Index the player", "index_walkman", "Player"),
    ("9", "Clean up stale files", "cleanup", "Player"),
    ("b", "Rebuild the iPod database", "ipod_db", "Player"),
    (
        "i",
        "Index library (changed folders)",
        "index_library",
        "Library",
    ),
    (
        "I",
        "Re-index whole library",
        "index_library_full",
        "Library",
    ),
    ("s", "Settings", "settings", "Setup"),
    ("l", "Accounts", "accounts", "Setup"),
    ("q", "Quit", "quit", "Setup"),
];

impl App {
    pub(super) fn dispatch(&mut self, action: &str) {
        crate::trace::mark(&format!("action {action}"));
        if !action_enabled(&self.config, action) {
            self.toast = why_not(&self.config, action).into();
            return;
        }
        match action {
            "quit" => self.should_quit = true,
            "sync" => self.do_sync(),
            "plan" => self.do_plan(),
            "choose" => self.open_picker(),
            "podcasts" => self.open_podcasts(),
            "refresh" => self.refresh_plan(),
            "playlists" => self.do_playlists(),
            "likes" => self.start_likes_refresh(),
            "scrobbles" => self.do_scrobbles(),
            "audiomuse" => self.do_audiomuse(),
            "cleanup" => self.do_cleanup(),
            "index_library" => self.do_index_library(false),
            "index_library_full" => self.do_index_library(true),
            "index_walkman" => self.do_index_walkman(),
            "ipod_db" => self.look_then(|app, _| app.ask_ipod_db()),
            "eject" => self.do_eject(),
            "settings" => self.open_settings(),
            "devices" => self.open_devices(),
            "accounts" => {
                self.page.go_to(SettingId::Typed(PromptKind::Account(
                    Account::ListenBrainzToken,
                )));
                self.open_settings();
            }
            _ => self.toast = format!("not implemented: {action}"),
        }
    }

    pub(super) fn handle_dashboard(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.menu > 0 {
                    self.menu -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.menu + 1 < ACTIONS.len() {
                    self.menu += 1;
                }
            }
            KeyCode::Enter => self.dispatch(ACTIONS[self.menu].2),
            KeyCode::Char('u') if update_line(self).is_some() => {
                self.page.go_to(match self.updates.replaced {
                    Some(_) => SettingId::Job(Job::Restart),
                    None => SettingId::Job(Job::InstallUpdate),
                });
                self.open_settings();
            }
            KeyCode::Char('r') => self.refresh_plan(),
            KeyCode::Esc | KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char(c) => {
                if let Some((_, _, action, _)) =
                    ACTIONS.iter().find(|(k, _, _, _)| *k == c.to_string())
                {
                    self.dispatch(action);
                }
            }
            _ => {}
        }
    }
}

/// The app title, drawn on the left of the header row.
fn header_title() -> Line<'static> {
    Line::from(Span::styled(
        format!(" {}", crate::channel::TITLE.to_uppercase()),
        bold(theme::LOGO),
    ))
}

/// Player and ListenBrainz status, drawn on the right of the header row.
pub(super) fn header<'a>(app: &'a App) -> Line<'a> {
    let link = app.drives.view().connected;
    let connected = link == Some(true);
    let lb_ready = app.config.credentials.listenbrainz_ready();
    let lb_user = app.config.credentials.listenbrainz_user.as_str();
    let (lb_text, lb_style) = match (lb_ready, lb_user.is_empty()) {
        (true, false) => (format!("{lb_user} ✓"), fg(MUTED)),
        (true, true) => ("token set ✓".to_string(), fg(MUTED)),
        (false, _) => ("not signed in".to_string(), fg(YELLOW)),
    };
    Line::from(vec![
        Span::styled(
            if connected { "● " } else { "○ " },
            fg(if connected { GREEN } else { MUTED }),
        ),
        Span::styled(
            app.config.device_name(),
            bold(if connected { GREEN } else { MUTED }),
        ),
        Span::styled(
            match link {
                Some(true) if app.config.settings.wifi_route().is_some() => " connected over Wi-Fi",
                Some(true) => " connected",
                Some(false) => " not connected",
                None => " checking…",
            },
            fg(if connected { GREEN } else { MUTED }),
        ),
        Span::styled("    listenbrainz ", fg(MUTED)),
        Span::styled(lb_text, lb_style),
        Span::raw(" "),
    ])
}

/// The header on every screen: title left, status right. Given room for
/// it (`badge::ROWS` tall), the little ferry sits left of the title.
pub(super) fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let mut row = Rect { height: 1, ..area };
    let status = header(app);
    let with_badge = area.height >= badge::ROWS && area.width >= badge::WIDTH + 1 + 14;
    if with_badge {
        frame.render_widget(badge::Badge { ms: clock::ms() }, area);
        // The title sits level with the ferry's hull.
        row = Rect {
            x: area.x + badge::WIDTH,
            y: area.y + badge::ROWS - 1,
            width: area.width - badge::WIDTH,
            height: 1,
        };
    }
    let title = header_title();
    let room = title.width() + status.width() + 2 <= row.width as usize;
    frame.render_widget(Paragraph::new(title), row);
    // on a narrow screen the status gives way to the title
    if room {
        frame.render_widget(Paragraph::new(status).alignment(Alignment::Right), row);
    }
}

fn bar_color(fraction: f64) -> Color {
    if fraction >= 0.9 {
        theme::OVER_LIMIT
    } else if fraction >= 0.7 {
        AMBER
    } else {
        GREEN
    }
}

pub(super) fn volume_used(app: &App, path: &str) -> u64 {
    if path.is_empty() {
        return 0;
    }
    if let Some((total, free)) = app.drives.view().space(path) {
        return total.saturating_sub(free);
    }
    app.report
        .as_ref()
        .and_then(|r| r.device_scans.get(path))
        .map(|s| s.total_size())
        .unwrap_or(0)
}

fn volume_cap(app: &App, path: &str, used: u64, max_gb: f64) -> u64 {
    if max_gb > 0.0 {
        (max_gb * 1024.0 * 1024.0 * 1024.0) as u64
    } else {
        let total = app.drives.view().space(path).map_or(0, |(total, _)| total);
        total.max(used)
    }
}

fn dest_mark<'a>(is_dest: bool) -> Span<'a> {
    if is_dest {
        Span::styled(" dest", bold(GREEN))
    } else {
        Span::styled(" unused", fg(FAINT))
    }
}

fn volume_file_count(app: &App, path: &str, kind: &str) -> Option<u64> {
    if path.is_empty() {
        return None;
    }
    if let Some(n) = app
        .report
        .as_ref()
        .and_then(|r| r.catalog_coverage.get(kind))
        .and_then(|v| v.as_ref())
        .map(|v| v.file_count as u64)
    {
        return Some(n);
    }
    app.report
        .as_ref()
        .and_then(|r| r.device_scans.get(path))
        .map(|s| s.files.len() as u64)
}

fn storage_line<'a>(
    label: &'a str,
    used: u64,
    total: u64,
    files: Option<u64>,
    is_dest: bool,
) -> Line<'a> {
    let filled = share(used, total);
    let mut sizes = if total == 0 {
        if used == 0 {
            "  —".to_string()
        } else {
            format!("  {}", format::human_size(used))
        }
    } else {
        format!(
            "  {} / {}",
            format::human_size(used),
            format::human_size(total)
        )
    };
    if let Some(n) = files {
        sizes.push_str(&format!("  {}", plural(n, "file")));
    }
    sizes.push(' ');
    let mut spans = vec![Span::raw(format!("{label:<10}"))];
    let bar = (filled, bar_color(filled));
    spans.extend(widgets::bar(&[bar], 16, theme::TRACK_BG));
    spans.push(Span::raw(sizes));
    spans.push(dest_mark(is_dest));
    Line::from(spans)
}

/// The dashboard footer: a rule, then the keys as keycaps with muted labels
/// (and the latest note, in yellow, when there is one).
fn draw_dashboard_footer(frame: &mut Frame, area: Rect, app: &App) {
    if app.toast.is_empty() {
        widgets::footer(
            frame,
            area,
            &[
                ("↑↓", "move"),
                ("⏎", "choose"),
                ("1–9", "or a letter: jump straight there"),
                ("r", "refresh preview"),
                ("q", "quit"),
            ],
            "",
        );
    } else {
        widgets::footer(
            frame,
            area,
            &[("↑↓", "move"), ("⏎", "choose"), ("q", "quit")],
            &app.toast,
        );
    }
}

/// The "This player" panel: which player, its limit, the other players.
fn player_lines(app: &App) -> Vec<Line<'static>> {
    let profile = app.config.settings.active_profile();
    let max = profile.map(|p| p.internal_max_gb).unwrap_or(0.0);
    let saved = app.config.settings.devices.len();
    let row = |label: &str, value: Span<'static>, hint: &str| {
        let mut spans = vec![Span::styled(format!("{label:<10}"), fg(MUTED)), value];
        if !hint.is_empty() {
            spans.push(Span::styled(format!("   {hint}"), fg(MUTED)));
        }
        Line::from(spans)
    };
    vec![
        row(
            "Device",
            Span::raw(format!(
                "{} · {}",
                app.config.device_name(),
                player_kind_label(app)
            )),
            "",
        ),
        row(
            "Max",
            Span::raw(if max > 0.0 {
                format!("{max:.1} GB internal")
            } else {
                "no limit".to_string()
            }),
            "s settings",
        ),
        row(
            "Players",
            Span::raw(format!("{saved} saved")),
            "d choose · c copies music",
        ),
    ]
}

pub(super) fn draw_dashboard(frame: &mut Frame, area: Rect, app: &App) {
    let narrow = area.width < 72;
    // A tall screen has a 2-row header, with the ferry beside the title.
    let header_h = 1 + u16::from(area.height >= 30);
    let storage_lines = storage_lines(app);
    let change_lines = sync_change_lines(app);
    let likes_lines = likes_summary_lines(app);
    let scrobble_lines = scrobble_lines(app);
    let player = player_lines(app);
    let news = update_line(app);

    // Rows: header, Storage | This sync, Menu | (This player, Likes,
    // Scrobbles), footer. The top row is as tall as its longer panel, and
    // both rows split at the same column, so the grid lines up.
    let top_h = storage_lines.len().max(change_lines.len()) as u16 + 2;
    let (player_h, likes_h) = (player.len() as u16 + 2, likes_lines.len() as u16 + 2);
    let storage_p = Paragraph::new(storage_lines).block(widgets::panel("Storage", LINE));
    let change_p = Paragraph::new(change_lines).block(widgets::panel("This sync", AMBER));
    let player_p = Paragraph::new(player).block(widgets::panel("This player", LINE));
    let likes_p = Paragraph::new(likes_lines).block(widgets::panel("Likes", LINE));
    let scrobble_p = Paragraph::new(scrobble_lines).block(widgets::panel("Scrobbles", LINE));

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h + u16::from(news.is_some())),
            Constraint::Length(if narrow { top_h * 2 } else { top_h }),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(area);
    draw_header(
        frame,
        Rect {
            height: if header_h >= badge::ROWS { header_h } else { 1 },
            ..rows[0]
        },
        app,
    );
    if let Some((news, act)) = news {
        let line = Line::from(vec![
            Span::styled(format!(" ● {news}   "), fg(AMBER)),
            keycap("u"),
            Span::styled(format!(" {act}"), fg(MUTED)),
        ]);
        let row = Rect {
            y: rows[0].y + header_h,
            height: 1,
            ..rows[0]
        };
        frame.render_widget(Paragraph::new(line), row);
    }
    let menu_area = if narrow {
        let stacked = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[1]);
        frame.render_widget(storage_p, stacked[0]);
        frame.render_widget(change_p, stacked[1]);
        rows[2]
    } else {
        let split = [Constraint::Percentage(50), Constraint::Percentage(50)];
        let top = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(split)
            .split(rows[1]);
        frame.render_widget(storage_p, top[0]);
        frame.render_widget(change_p, top[1]);
        let lower = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(split)
            .split(rows[2]);
        let right = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(player_h),
                Constraint::Length(likes_h),
                Constraint::Min(4),
            ])
            .split(lower[1]);
        frame.render_widget(player_p, right[0]);
        frame.render_widget(likes_p, right[1]);
        frame.render_widget(scrobble_p, right[2]);
        lower[0]
    };

    draw_menu(frame, menu_area, app);
    draw_dashboard_footer(frame, rows[3], app);
}

/// The "Storage" panel: how full the player is, the library and its index.
fn storage_lines(app: &App) -> Vec<Line<'static>> {
    let drives = app.drives.view();
    let (internal, sd) = (&drives.internal, &drives.sd);
    let dest_internal = drives.dest_is_internal();
    let internal_used = volume_used(app, internal);
    let sd_used = volume_used(app, sd);
    let profile = app.config.settings.active_profile();
    let internal_cap = volume_cap(
        app,
        internal,
        internal_used,
        profile.map(|p| p.internal_max_gb).unwrap_or(0.0),
    );
    let sd_cap = volume_cap(
        app,
        sd,
        sd_used,
        profile.map(|p| p.sd_max_gb).unwrap_or(0.0),
    );
    let albums = app
        .report
        .as_ref()
        .and_then(|r| r.plan.as_ref())
        .map(|p| p.source_artists.len())
        .unwrap_or(0);
    let source_bytes = app
        .report
        .as_ref()
        .map(|r| r.source_total_bytes)
        .unwrap_or(0);
    let index_line = app
        .report
        .as_ref()
        .map(|r| sync::catalog_index_line(r, dest_internal, drives.connected))
        .unwrap_or_else(|| "Library index never · Walkman index never".into());
    let excluded = app.config.excluded_albums();
    let mut lines = vec![
        storage_line(
            "Internal",
            internal_used,
            internal_cap,
            volume_file_count(app, internal, catalog::KIND_INTERNAL),
            dest_internal,
        ),
        if app.config.settings.has_sd_slot() {
            storage_line(
                "SD card",
                sd_used,
                sd_cap,
                volume_file_count(app, sd, catalog::KIND_SD),
                !dest_internal && !sd.is_empty(),
            )
        } else {
            Line::from(vec![
                Span::raw(format!("{:<10}", "SD card")),
                Span::styled("none — an iPod has no card slot", fg(FAINT)),
            ])
        },
        Line::from(vec![
            Span::raw("Source    "),
            Span::styled(format::human_size(source_bytes), bold(TEXT)),
            Span::raw(format!("   {}", plural(albums, "album"))),
        ]),
        Line::from(vec![
            Span::raw("Excluded  "),
            Span::styled(
                if excluded.is_empty() {
                    "none".into()
                } else {
                    plural(excluded.len(), "album")
                },
                fg(MUTED),
            ),
        ]),
        Line::from(Span::styled(index_line, fg(MUTED))),
    ];
    if dest_internal && sd_used > 0 {
        lines.push(Line::from(Span::styled(
            "SD leftover will be cleared",
            fg(YELLOW),
        )));
    }
    if !dest_internal && internal_used > 0 {
        lines.push(Line::from(Span::styled(
            "Internal leftover will be cleared",
            fg(YELLOW),
        )));
    }
    lines
}

fn scrobble_lines(app: &App) -> Vec<Line<'static>> {
    vec![
        Line::from(Span::styled(
            app.scrobble_note.clone(),
            if app.scrobble_pending > 0 {
                fg(GREEN)
            } else {
                fg(MUTED)
            },
        )),
        Line::from(vec![
            keycap("6"),
            Span::styled(" upload to ListenBrainz", fg(MUTED)),
        ]),
    ]
}

fn draw_menu(frame: &mut Frame, area: Rect, app: &App) {
    // a heading above each group; the selection still counts menu items only
    let mut items: Vec<ListItem> = Vec::new();
    let mut selected_row = 0;
    let mut selected_enabled = true;
    let mut group = "";
    for (i, (k, label, action, g)) in ACTIONS.iter().enumerate() {
        if *g != group {
            group = g;
            items.push(ListItem::new(Line::from(Span::styled(
                format!(" {g}"),
                fg(GROUP),
            ))));
        }
        let enabled = action_enabled(&app.config, action);
        if i == app.menu {
            selected_row = items.len();
            selected_enabled = enabled;
        }
        let style = menu_item_style(i == app.menu, enabled);
        items.push(ListItem::new(Line::from(vec![Span::styled(
            format!("   {k}  {label}"),
            style,
        )])));
    }
    let mut state = ListState::default();
    state.select(Some(selected_row));
    frame.render_stateful_widget(
        List::new(items)
            .block(widgets::panel("Menu", LINE).padding(Padding::ZERO))
            // the whole row lights up, as in the design
            .highlight_style(menu_item_style(true, selected_enabled))
            .highlight_symbol("▸"),
        area,
        &mut state,
    );
}

fn sync_change_lines(app: &App) -> Vec<Line<'static>> {
    let mut lines = music_change_lines(app);
    if let Some(note) = &app.podcast_note {
        // under the music, which comes first or second
        let at = lines.len().min(2);
        lines.insert(at, note.line());
    }
    lines
}

fn music_change_lines(app: &App) -> Vec<Line<'static>> {
    if !app.plan_shown {
        return vec![
            Line::from(Span::styled("No changes yet", fg(MUTED))),
            music_line(app),
            Line::from(vec![
                Span::styled("Preview with ", fg(MUTED)),
                keycap("2"),
                Span::styled(" or choose music with ", fg(MUTED)),
                keycap("4"),
            ]),
        ];
    }
    let Some(report) = &app.report else {
        return vec![
            Line::from(Span::styled("no scan yet — press r", fg(MUTED))),
            music_line(app),
        ];
    };
    let Some(plan) = &report.plan else {
        return vec![
            Line::from(Span::styled(
                if report.blocked.is_empty() {
                    "no plan — press r".to_string()
                } else {
                    report.blocked.clone()
                },
                fg(MUTED),
            )),
            music_line(app),
        ];
    };
    let Some(changes) = app.changes() else {
        return Vec::new();
    };
    let diff = &changes.diff;
    let additions = diff.added.len();
    let modified = diff.modified.len();
    let deletions = diff.removed.len();
    let jobs = diff.add_files() as usize;
    let remove_files = diff.remove_files() as usize;

    let label = |t: &str| Span::raw(format!("{t:<10}"));
    let mut lines = vec![
        Line::from(vec![
            label("Albums"),
            Span::styled(format!("+{additions}"), fg(GREEN)),
            Span::raw(" add   "),
            Span::styled(format!("~{modified}"), fg(YELLOW)),
            Span::raw(" modify   "),
            Span::styled(format!("−{deletions}"), fg(RED)),
            Span::raw(" remove"),
        ]),
        music_line(app),
        Line::from(vec![
            label("Files"),
            Span::styled(jobs.to_string(), bold(GREEN)),
            Span::raw(" to copy · "),
            Span::styled(remove_files.to_string(), bold(RED)),
            Span::raw(" to remove"),
        ]),
    ];
    let budget = planned_budget(app, report);
    let planned = source_planned_bytes(plan);
    lines.push(Line::from(vec![
        label("Size"),
        Span::styled(size_words(planned, budget, diff), fg(MUTED)),
    ]));
    lines.push(Line::from(vec![
        label("Playlists"),
        Span::styled(format!("{} placed", plan.playlist.len()), fg(MUTED)),
    ]));
    if budget > 0 && planned > budget {
        lines.push(Line::from(Span::styled(
            format!(
                "OVERFLOW short {}",
                format::human_size(planned.saturating_sub(budget))
            ),
            bold(RED),
        )));
    }
    lines
}

/// The most the plan may take up on the player; 0 is no limit.
fn planned_budget(app: &App, report: &ScanReport) -> u64 {
    let drives = app.drives.view();
    let held = report
        .device_scans
        .get(&drives.dest)
        .map(|s| s.total_size())
        .unwrap_or(0);
    let free = || Some(drives.space(&drives.dest)?.1);
    app.config
        .budget_bytes(drives.dest_is_internal(), held, free)
}

/// `40 GB of 58 GB · net +1.2 GB (+3 albums)`
fn size_words(planned: u64, budget: u64, diff: &sync::PlanDiff) -> String {
    let albums = diff.added.len() as i64 - diff.removed.len() as i64;
    let bytes = diff.net_bytes();
    let net = format!(
        "net {}{} ({}{})",
        if bytes >= 0 { "+" } else { "−" },
        format::human_size(bytes.unsigned_abs()),
        if albums >= 0 { "+" } else { "" },
        plural(albums, "album")
    );
    let planned = format::human_size(planned);
    match budget {
        0 => format!("{planned} · {net}"),
        most => format!("{planned} of {} · {net}", format::human_size(most)),
    }
}

/// "Music     whole library   4 choose", or the chosen music in amber.
fn music_line(app: &App) -> Line<'static> {
    let sel = app.config.selection();
    Line::from(vec![
        Span::raw("Music     "),
        Span::styled(
            if sel.is_default() {
                sel.summary()
            } else {
                format!(
                    "only chosen — {}",
                    sel.summary().trim_start_matches("chosen: ")
                )
            },
            if sel.is_default() {
                Style::default()
            } else {
                fg(AMBER)
            },
        ),
        Span::styled("   4 choose", fg(MUTED)),
    ])
}

pub(super) fn source_planned_bytes(plan: &sync::LibraryPlan) -> u64 {
    plan.assignments
        .keys()
        .map(|name| {
            plan.source_files
                .get(name)
                .map(|v| v.iter().map(|e| e.size).sum::<u64>())
                .unwrap_or(0)
        })
        .sum::<u64>()
        // files chosen one by one (selection, sample, playlist tracks)
        + plan.extra_files.iter().map(|e| e.size).sum::<u64>()
        + plan.companions.iter().map(|e| e.size).sum::<u64>()
}

pub(super) fn player_kind_label(app: &App) -> String {
    let profile = app.config.settings.active_profile();
    let kind = profile.map(|p| p.device_kind).unwrap_or_default();
    let firmware = profile
        .filter(|p| p.device_kind == PlayerKind::Ipod)
        .map(|p| {
            let drives = app.drives.view();
            drives.firmware(&p.internal_drive, &p.ipod_firmware)
        })
        .unwrap_or_default();
    sprites::device_label(
        kind,
        profile.map(|p| p.model.as_str()).unwrap_or_default(),
        firmware,
    )
}

fn cinder_only(action: &str) -> bool {
    matches!(action, "audiomuse" | "scrobbles")
}

pub(super) fn action_enabled(config: &AppConfig, action: &str) -> bool {
    if config.is_zune() {
        return zune_action(action);
    }
    if action == "ipod_db" || action == "navidrome" || action == "podcasts" {
        return config.is_ipod();
    }
    if action == "eject" {
        // ADB/MTP players are not mounted volumes; there is nothing to eject.
        // Both folders of one are such addresses, so no drive has to be asked.
        let saved = config.settings.active_profile();
        return config.settings.wifi_route().is_none()
            && !saved.is_some_and(|p| storage::is_remote(&p.internal_drive))
            && !storage::is_remote(&config.sd_drive());
    }
    if action == "scrobbles" && config.settings.wifi_route().is_some() {
        // the log is beside the music folder, which is all that Wi-Fi reaches
        return false;
    }
    // Rockbox writes `.scrobbler.log`; AudioMuse mixes become iPod playlists.
    !(cinder_only(action) && config.is_android())
}

/// Why an item is greyed out.
fn why_not(config: &AppConfig, action: &str) -> &'static str {
    let over_wifi = config.settings.wifi_route().is_some();
    match action {
        "eject" if config.is_zune() => "nothing to eject — unplug the Zune when no task is running",
        "eject" if over_wifi => "nothing to eject — the Walkman is on Wi-Fi, not plugged in",
        "eject" => "nothing to eject — a player over ADB/MTP is no drive here",
        "scrobbles" if over_wifi => {
            "the Walkman's list of plays is out of reach over Wi-Fi — plug in its cable"
        }
        _ if config.is_zune() => crate::zune::NOT_YET,
        "ipod_db" => "only for an iPod",
        "podcasts" => "podcasts go on iPods and Zunes only",
        "scrobbles" => "not used on this Walkman — its own apps can send plays",
        _ => "not available on this Walkman",
    }
}

/// What a Zune can do: everything but the iPod's database, AudioMuse mixes
/// and Navidrome playlists (both written as files on the player), and eject
/// (it isn't a mounted volume).
fn zune_action(action: &str) -> bool {
    matches!(
        action,
        "choose"
            | "podcasts"
            | "sync"
            | "plan"
            | "refresh"
            | "playlists"
            | "likes"
            | "scrobbles"
            | "cleanup"
            | "index_walkman"
            | "devices"
            | "index_library"
            | "index_library_full"
            | "settings"
            | "accounts"
            | "quit"
    )
}

fn menu_item_style(selected: bool, enabled: bool) -> Style {
    if !enabled {
        let mut style = fg(theme::DISABLED).add_modifier(Modifier::DIM);
        if selected {
            style = style.bg(theme::DISABLED_BG);
        }
        return style;
    }
    if selected {
        theme::chosen()
    } else {
        Style::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SyncStep;
    use crate::tui::draw;
    use crate::tui::settings_screen::{sync_step_on, sync_step_value, toggle_sync_step};
    use crate::tui::testing::{render, settings_app};
    use crate::walkman;

    #[test]
    fn ipod_db_action_only_for_ipods() {
        let mut config = AppConfig {
            settings: walkman::SyncSettings::default(),
            credentials: Default::default(),
            new_walkman: String::new(),
            detected: Vec::new(),
        };
        config.settings.active_profile_mut().device_kind = PlayerKind::Ipod;
        assert!(action_enabled(&config, "ipod_db"));
        assert!(action_enabled(&config, "scrobbles"));
        assert!(action_enabled(&config, "audiomuse"));
        config.settings.active_profile_mut().device_kind = PlayerKind::Cinder;
        assert!(!action_enabled(&config, "ipod_db"));
        assert!(ACTIONS
            .iter()
            .any(|(k, _, a, _)| *k == "b" && *a == "ipod_db"));
        assert!(ACTIONS
            .iter()
            .any(|(k, _, a, _)| *k == "e" && *a == "eject"));
        assert!(action_enabled(&config, "eject"));
        let keys: std::collections::HashSet<_> = ACTIONS.iter().map(|(k, _, _, _)| *k).collect();
        assert_eq!(keys.len(), ACTIONS.len(), "menu keys are unique");
        // each group's items sit together, so each group gets one heading
        let mut seen: Vec<&str> = Vec::new();
        for (_, _, _, g) in ACTIONS {
            if seen.last() != Some(g) {
                assert!(!seen.contains(g), "group {g} is split");
                seen.push(g);
            }
        }
        // AudioMuse and Navidrome are pulled from Playlists, not their own items
        assert!(!ACTIONS
            .iter()
            .any(|(_, _, a, _)| *a == "audiomuse" || *a == "navidrome"));
        config.settings.active_profile_mut().device_kind = PlayerKind::Ipod;
        assert!(crate::playlists::pull_sources(&config).is_empty());
        config.credentials.audiomuse_url = "http://am".into();
        assert_eq!(crate::playlists::pull_sources(&config), vec!["AudioMuse"]);
        config.credentials.navidrome_url = "http://nd".into();
        config.credentials.navidrome_api_key = "key".into();
        assert_eq!(
            crate::playlists::pull_sources(&config),
            vec!["AudioMuse", "Navidrome"]
        );
        config.settings.active_profile_mut().device_kind = PlayerKind::Cinder;
        assert_eq!(
            crate::playlists::pull_sources(&config),
            vec!["AudioMuse"],
            "Navidrome is iPod-only"
        );
        // Sync's switches: likes and Navidrome on, AudioMuse off; each flips
        assert!(sync_step_on(&config, SyncStep::Likes));
        assert!(sync_step_on(&config, SyncStep::Navidrome));
        assert!(!sync_step_on(&config, SyncStep::AudioMuse));
        assert_eq!(sync_step_value(&config, SyncStep::Navidrome), "on");
        config.credentials.navidrome_api_key.clear();
        let idle = sync_step_value(&config, SyncStep::Navidrome);
        assert_eq!(idle, "on, but Navidrome is not set up");
        for step in [
            SyncStep::Likes,
            SyncStep::Navidrome,
            SyncStep::AudioMuse,
            SyncStep::ListenBrainzPlays,
        ] {
            let was = sync_step_on(&config, step);
            assert_eq!(toggle_sync_step(&mut config, step), !was, "{step:?}");
            assert_eq!(sync_step_on(&config, step), !was, "{step:?}");
        }
        assert!(
            !config
                .settings
                .active_profile()
                .unwrap()
                .ipod_listenbrainz_plays
        );
        // the defaults are not written to sync.json; a changed switch is
        let json = serde_json::to_string(&walkman::SyncSettings::default()).unwrap();
        assert!(!json.contains("sync_steps"), "{json}");
        assert!(serde_json::to_string(&config.settings)
            .unwrap()
            .contains("\"audiomuse\":true"));
        // labels name tasks, not services or one kind of player
        for (_, label, _, _) in ACTIONS {
            assert!(
                !label.contains("Walkman") && !label.contains("ListenBrainz"),
                "{label}"
            );
        }
    }

    #[test]
    fn android_menu_dims_cinder_only_actions() {
        assert!(cinder_only("audiomuse"));
        assert!(cinder_only("scrobbles"));
        assert!(!cinder_only("sync"));
        assert!(!cinder_only("likes"));
        let dim = menu_item_style(false, false);
        assert!(dim.add_modifier.contains(ratatui::style::Modifier::DIM));
        let live = menu_item_style(true, true);
        assert!(live.add_modifier.contains(ratatui::style::Modifier::BOLD));
    }

    #[test]
    fn a_drive_with_a_limit_is_not_asked_for_its_free_space() {
        let mut app = settings_app(PlayerKind::Cinder);
        app.config.set_internal_max_gb(2.0);
        let asked = || panic!("asked");
        assert_eq!(app.config.budget_bytes(true, 0, asked), 2 << 30);
        // no limit on the card; a drive that says nothing sets none either
        assert_eq!(app.config.budget_bytes(false, 5, || None), 0);
    }

    #[test]
    fn this_sync_waits_for_a_preview_or_a_music_change() {
        let mut app = App::new();
        let text = |app: &App| {
            sync_change_lines(app)
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(text(&app).starts_with("No changes yet"), "{}", text(&app));
        // a preview (or a saved music change) asks for the plan
        app.plan_shown = true;
        assert!(!text(&app).contains("No changes yet"), "{}", text(&app));
    }

    #[test]
    fn ipod_shows_no_sd_card_and_rebuild_item() {
        let mut app = App::new();
        let profile = app.config.settings.active_profile_mut();
        profile.device_kind = PlayerKind::Ipod;
        profile.sd_drive = "/Volumes/OTHER/Music".into();
        let body = render(&app, 120, 40);
        assert!(body.contains("none — an iPod has no card slot"), "{body}");
        assert!(body.contains("Rebuild the iPod database"), "{body}");
        app.page.go_to(SettingId::Typed(PromptKind::InternalMax));
        app.open_settings();
        app.load_settings();
        let body = render(&app, 120, 60);
        assert!(
            body.contains("Storage") && body.contains("iPod firmware"),
            "{body}"
        );
        assert!(!body.contains("SD card"), "{body}");
        assert!(!body.contains("/Volumes/OTHER"), "{body}");
    }

    #[test]
    fn a_tall_dashboard_has_the_ferry_beside_the_title() {
        let shot = |h: u16| {
            let app = App::new();
            let backend = ratatui::backend::TestBackend::new(120, h);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal.draw(|f| draw(f, &app)).unwrap();
            let buf = terminal.backend().buffer().clone();
            let row = |y: u16| {
                (0..120)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            };
            (0..2).map(row).collect::<Vec<_>>()
        };
        let tall = shot(30);
        assert!(tall[1][..40].contains('▀'), "{tall:?}");
        assert!(tall[1].contains("MEDIA FERRY"), "{tall:?}");
        let short = shot(28);
        assert!(short[0].contains("MEDIA FERRY"), "{short:?}");
        assert!(!short.concat().contains('▀'), "{short:?}");
    }

    #[test]
    fn menu_offers_choose_music_on_key_4() {
        assert!(ACTIONS
            .iter()
            .any(|(k, _, a, g)| *k == "4" && *a == "choose" && *g == "Sync"));
        assert!(crate::settings::ROWS
            .iter()
            .any(|r| r.id == SettingId::Job(Job::ChooseMusic)));
    }

    #[test]
    fn podcasts_are_on_key_7_for_players_that_take_them() {
        assert!(ACTIONS
            .iter()
            .any(|(k, _, a, g)| *k == "7" && *a == "podcasts" && *g == "Sync"));
        let mut config = App::new().config;
        for (kind, on) in [
            (PlayerKind::Ipod, true),
            (PlayerKind::Zune, true),
            (PlayerKind::Cinder, false),
        ] {
            config.set_device_kind(kind);
            assert_eq!(action_enabled(&config, "podcasts"), on, "{kind}");
        }
    }

    #[test]
    fn a_zune_offers_only_what_this_build_can_do() {
        for on in [
            "choose",
            "sync",
            "plan",
            "refresh",
            "index_walkman",
            "devices",
            "index_library",
            "settings",
            "accounts",
            "quit",
            "playlists",
            "likes",
            "scrobbles",
            "cleanup",
        ] {
            assert!(zune_action(on), "{on}");
        }
        for off in ["eject", "ipod_db", "audiomuse", "navidrome"] {
            assert!(!zune_action(off), "{off}");
        }
    }

    /// Over Wi-Fi only the music folder is reached. Each item says so.
    #[test]
    fn what_wifi_cannot_reach_is_greyed_out_with_its_reason() {
        use crate::musicos::player::Route;
        let mut app = crate::tui::testing::settings_app(PlayerKind::Stock);
        app.config.credentials.audiomuse_url = "http://muse".into();
        assert!(action_enabled(&app.config, "scrobbles"));
        assert_eq!(crate::playlists::pull_sources(&app.config), ["AudioMuse"]);
        app.config.settings.active_profile_mut().wifi_serial = "ab12cd".into();
        app.config.settings.over_wifi = walkman::OverWifi::Here(Route {
            serial: "ab12cd".into(),
            sd: Some(1),
            internal: Some(1),
        });
        for (action, why) in [("scrobbles", "out of reach"), ("eject", "on Wi-Fi")] {
            app.dispatch(action);
            assert!(app.toast.contains(why), "{action}: {}", app.toast);
        }
        for action in ["sync", "plan", "likes", "playlists", "cleanup"] {
            assert!(action_enabled(&app.config, action), "{action}");
        }
        assert!(crate::playlists::pull_sources(&app.config).is_empty());
        app.do_audiomuse();
        assert!(app.toast.contains("cable") && !app.busy, "{}", app.toast);
    }
}
