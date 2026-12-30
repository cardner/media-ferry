//! The players: those plugged in and those saved, one tile each.

use super::scanned::{PlayerNotes, Scanned};
use crate::player::PlayerKind;
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};
use ratatui::Frame;

use super::confirm::ConfirmAction;
use super::dashboard::draw_header;
use super::drives::DriveView;
use super::pictures::{image_id, CELL_ASPECT, IMAGE_PROTOCOL, PLACEMENTS};
use super::task::TaskResult;
use super::tiles::Tiles;
use super::wifi::Want;
use super::{tiles, App, Screen};
use crate::eject;
use crate::sprites::{self, Picture};
use crate::storage::volume;
use crate::sync::{self, AppConfig};
use crate::ui::text::{cut, cut_start};
use crate::ui::theme::{self, bold, fg, terminal, AMBER};
use crate::ui::widgets::{self, share};
use crate::util::format;
use crate::walkman::{self, DetectedDevice};

impl App {
    /// Looks for players, then goes on with `then` on the screen shown now.
    /// Looking can take seconds, so a task does it.
    pub(super) fn look_then(&mut self, then: fn(&mut App, bool)) {
        let mut config = self.config.clone();
        self.spawn("Looking for players", move |p| {
            p("Detecting Walkmans and iPods...", 0, 0);
            let _look = volume::OneLook::start();
            let changed = config.refresh_drives();
            let source = config.library();
            TaskResult::Looked {
                drives: DriveView::read(&config, source, &DriveView::default()),
                config,
                changed,
                then,
            }
        });
    }

    pub(super) fn do_eject(&mut self) {
        if self.busy {
            self.toast = "wait for the current task to finish before ejecting".into();
            return;
        }
        self.look_then(|app, _| app.ask_eject());
    }

    fn ask_eject(&mut self) {
        let volumes = match eject::player_volumes(&self.config) {
            Ok(volumes) => volumes,
            Err(why) => {
                self.toast = why;
                return;
            }
        };
        let name = self.config.device_name();
        let mut rows = vec![format!("Player: {name}"), String::new()];
        rows.extend(
            volumes
                .iter()
                .map(|v| format!("  {:<8}  {}", v.label, v.root)),
        );
        rows.push(String::new());
        rows.push("Unmounts every volume above so the player can be unplugged safely.".into());
        self.show_text("Eject the player", rows);
        self.ask(&format!("Eject {name} now?"), ConfirmAction::Eject);
    }

    pub(super) fn open_devices(&mut self) {
        self.devices_idx = device_entries(&self.config, self.drives.view())
            .iter()
            .position(|e| e.active)
            .unwrap_or(0);
        self.screen = Screen::Devices;
        self.scan_devices();
    }

    fn scan_devices(&mut self) {
        let config = self.config.clone();
        self.spawn("Looking for players", move |p| {
            p("Detecting Walkmans and iPods...", 0, 0);
            TaskResult::Devices(config.detect_devices())
        });
    }

    pub(super) fn handle_devices(&mut self, code: KeyCode) {
        let entries = device_entries(&self.config, self.drives.view());
        let grid = self.caches.devices_grid.get();
        if let Some(idx) = grid.moved(self.devices_idx, entries.len(), code) {
            self.devices_idx = idx;
            return;
        }
        match code {
            KeyCode::Char('r') => self.scan_devices(),
            KeyCode::Char('w') => self.open_wifi(Want::Around, Screen::Devices),
            KeyCode::Char('c') => {
                let Some(entry) = entries.get(self.devices_idx).cloned() else {
                    return;
                };
                self.offer_copy_selection(&entry);
            }
            KeyCode::Char('f') => {
                let key = entries.get(self.devices_idx).map(|e| e.key.clone());
                match key {
                    Some(Some(key)) => self.ask_to_forget(&key),
                    Some(None) => self.ask_to_forget(""),
                    None => {}
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Dashboard,
            KeyCode::Enter => {
                let Some(entry) = entries.get(self.devices_idx).cloned() else {
                    return;
                };
                self.choose_device(entry);
            }
            _ => {}
        }
    }

    /// `c` on the Devices screen: copy the highlighted player's chosen music
    /// to the active player, after a confirm.
    fn offer_copy_selection(&mut self, entry: &DeviceEntry) {
        let settings = &self.config.settings;
        let Some(active) = settings.active_profile() else {
            self.toast = "choose a player first (⏎), then copy music to it".into();
            return;
        };
        let Some(key) = entry.key.clone() else {
            self.toast = "this player is not saved yet: use it once (⏎) first".into();
            return;
        };
        if entry.active {
            self.toast = "highlight another player to copy its music to this one".into();
            return;
        }
        let Some(from) = settings.devices.get(&key) else {
            return;
        };
        if from.selection == active.selection {
            self.toast = format!("{} already has the same music chosen", active_name(active));
            return;
        }
        let question = format!(
            "Copy the music chosen for {} ({}) to {}? It replaces {} there",
            entry.name,
            from.selection.summary(),
            active_name(active),
            active.selection.summary()
        );
        self.confirm.copy_from = Some(key);
        self.ask(&question, ConfirmAction::CopySelection);
    }

    pub(super) fn copy_selection(&mut self) {
        let Some(key) = self.confirm.copy_from.take() else {
            return;
        };
        let Some(summary) = copy_selection_from(&mut self.config, &key) else {
            return;
        };
        match self.config.persist() {
            Ok(_) => {
                self.toast = format!("music on this player: {summary}");
                if self.config.dest_is_connected() {
                    self.replan();
                }
            }
            Err(e) => self.toast = format!("could not save sync.json: {e}"),
        }
    }

    fn choose_device(&mut self, entry: DeviceEntry) {
        self.toast.clear();
        if let Some(device) = entry.device {
            // Return to the dashboard once the new player is scanned.
            self.screen = Screen::Dashboard;
            self.plan_shown = false;
            let mut config = self.config.clone();
            self.likes.forget();
            self.spawn("Switching player", move |p| {
                p("Binding player...", 0, 0);
                config.select_device(&device);
                let report = sync::build_scan_report(&config, sync::ScanOpts::CATALOG, p);
                TaskResult::scan(config, report)
            });
        } else if let Some(key) = entry.key {
            if self.config.select_saved(&key) {
                self.set_report(None);
                self.plan_shown = false;
                self.likes.forget();
                self.toast = format!("{} selected — not connected", entry.name);
                self.screen = Screen::Dashboard;
                let profile = &self.config.settings.devices[&key];
                if !profile.wifi_serial.is_empty() {
                    let want = Want::Saved {
                        serial: profile.wifi_serial.clone(),
                        last: profile.wifi_address.clone(),
                    };
                    self.open_wifi(want, Screen::Dashboard);
                }
            }
        }
    }

    pub(super) fn start_eject(&mut self) {
        let volumes = match eject::player_volumes(&self.config) {
            Ok(volumes) => volumes,
            Err(why) => {
                self.toast = why;
                return;
            }
        };
        let mut config = self.config.clone();
        let name = config.device_name();
        self.spawn("Ejecting", move |p| {
            let result = eject::eject_volumes(&volumes, p);
            if !result.ok {
                return TaskResult::Logs {
                    title: "Eject failed".into(),
                    logs: result.logs,
                    rescan: false,
                };
            }
            // rescan so the dashboard shows it disconnected, then list the
            // players still plugged in to choose from
            p("Looking for players...", 0, 0);
            let _ = config.refresh_drives();
            let devices = config.detect_devices();
            let report = sync::build_scan_report(&config, sync::ScanOpts::CATALOG, p);
            TaskResult::Ejected {
                name,
                notes: PlayerNotes::read(&config, &report),
                scanned: Scanned::new(config, report),
                devices,
            }
        });
    }

    pub(super) fn finish_eject(&mut self, name: &str, others: Vec<DetectedDevice>) {
        self.config.detected = others;
        self.likes.forget();
        self.devices_idx = 0;
        self.screen = Screen::Devices;
        self.toast = format!("{name} ejected — safe to unplug; choose a player");
    }

    pub(super) fn finish_device_scan(&mut self, found: Vec<DetectedDevice>) {
        self.config.detected = found;
        let count = device_entries(&self.config, self.drives.view()).len();
        self.devices_idx = self.devices_idx.min(count.saturating_sub(1));
        self.screen = Screen::Devices;
    }
}

/// One card on the Devices screen: a plugged-in player, or a saved one that is not.
#[derive(Clone, Debug)]
pub(super) struct DeviceEntry {
    pub(super) key: Option<String>,
    pub(super) name: String,
    pub(super) kind: PlayerKind,
    /// Model the player reports, else the one its profile last saw.
    pub(super) model: String,
    pub(super) device: Option<DetectedDevice>,
    pub(super) active: bool,
    /// The music chosen for it (empty: the whole library).
    pub(super) music: String,
    /// iPod only: its firmware sub-type for the label (empty: unknown).
    pub(super) firmware: String,
    /// Paired over Wi-Fi, and not plugged in.
    pub(super) wifi: bool,
    /// It answers over Wi-Fi now.
    pub(super) reached: bool,
    /// Paired over Wi-Fi, plugged in or not.
    pub(super) paired: bool,
}

impl DeviceEntry {
    /// `NW-ZX300 · Cinder`, `iPod · Rockbox` or `NW-ZX300A · Wi-Fi`.
    fn label(&self) -> String {
        match self.wifi {
            true if self.model.is_empty() => "Walkman · Wi-Fi".into(),
            true => format!("{} · Wi-Fi", self.model),
            false => sprites::device_label(self.kind, &self.model, &self.firmware),
        }
    }
}

/// Give the active player the music chosen for the player saved as `key`.
/// Returns the copied selection's summary.
fn copy_selection_from(config: &mut AppConfig, key: &str) -> Option<String> {
    let selection = config.settings.devices.get(key)?.selection.clone();
    let summary = selection.summary();
    config.settings.active_profile_mut().selection = selection;
    Some(summary)
}

fn active_name(profile: &walkman::DeviceProfile) -> String {
    if profile.name.is_empty() {
        "this player".into()
    } else {
        profile.name.clone()
    }
}

fn music_badge(profile: Option<&walkman::DeviceProfile>) -> String {
    profile
        .filter(|p| !p.selection.is_default())
        .map(|p| p.selection.summary())
        .unwrap_or_default()
}

/// Plugged-in players first (in detection order), then saved players that are
/// not connected.
pub(super) fn device_entries(config: &AppConfig, drives: &DriveView) -> Vec<DeviceEntry> {
    let settings = &config.settings;
    let mut entries = Vec::new();
    let mut seen = Vec::new();
    for device in &config.detected {
        let key = device.profile_key(settings);
        let profile = key.as_ref().and_then(|k| settings.devices.get(k));
        let name = profile
            .map(|p| p.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| device.label.clone());
        // What the plugged-in volumes prove (Cinder or iPod files, Sony's
        // stock ones) beats a stale saved kind; with no proof, as over adb,
        // the profile's kind stands.
        let kind = device.shown_kind(profile.map(|p| p.device_kind));
        let firmware = if kind == PlayerKind::Ipod {
            let setting = profile.map_or("", |p| p.ipod_firmware.as_str());
            drives.firmware(&device.internal, setting).to_string()
        } else {
            String::new()
        };
        let model = if device.model.is_empty() {
            profile.map(|p| p.model.clone()).unwrap_or_default()
        } else {
            device.model.clone()
        };
        if let Some(k) = &key {
            seen.push(k.clone());
        }
        entries.push(DeviceEntry {
            active: key.as_deref() == Some(settings.active_device.as_str()),
            music: music_badge(profile),
            key,
            name,
            kind,
            model,
            firmware,
            wifi: false,
            reached: false,
            paired: profile.is_some_and(|p| !p.wifi_serial.is_empty()),
            device: Some(device.clone()),
        });
    }
    for (key, profile) in &settings.devices {
        if key == walkman::PENDING_DEVICE_ID || seen.contains(key) {
            continue;
        }
        entries.push(DeviceEntry {
            key: Some(key.clone()),
            name: if profile.name.is_empty() {
                key.clone()
            } else {
                profile.name.clone()
            },
            kind: profile.device_kind,
            model: profile.model.clone(),
            device: None,
            wifi: !profile.wifi_serial.is_empty(),
            paired: !profile.wifi_serial.is_empty(),
            reached: *key == settings.active_device && settings.wifi_route().is_some(),
            active: *key == settings.active_device,
            music: music_badge(Some(profile)),
            firmware: crate::ipod::Firmware::parse_setting(&profile.ipod_firmware)
                .filter(|_| profile.device_kind == PlayerKind::Ipod)
                .map(|f| f.short_label().to_string())
                .unwrap_or_default(),
        });
    }
    entries
}

fn kind_accent(kind: PlayerKind) -> Color {
    match kind {
        PlayerKind::Ipod => theme::SILVER,
        PlayerKind::Stock => theme::BLUE,
        PlayerKind::Android => theme::TEAL,
        PlayerKind::Cinder | PlayerKind::Zune => AMBER,
    }
}

struct SpriteView {
    picture: Picture,
    connected: bool,
    /// Sprite height in pixels (two per terminal row).
    height: usize,
}

impl Widget for SpriteView {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let (width, cells) = sprites::cells(self.picture, self.connected, self.height);
        let w = width as u16;
        let h = (cells.len() / width.max(1)) as u16;
        if area.width < w || area.height < h {
            return;
        }
        let ox = area.x + (area.width - w) / 2;
        for y in 0..h {
            for x in 0..w {
                let cell = cells[(y * w + x) as usize];
                let (ch, style) = match (cell.top, cell.bottom) {
                    (None, None) => continue,
                    (Some(t), None) => ('▀', fg(theme::rgb(t))),
                    (None, Some(b)) => ('▄', fg(theme::rgb(b))),
                    // Same colour top and bottom: a space on that background
                    // fills the whole cell, where `▀` leaves a stripe in
                    // terminals with extra line spacing.
                    (Some(t), Some(b)) if t == b => (' ', Style::default().bg(theme::rgb(t))),
                    (Some(t), Some(b)) => ('▀', fg(theme::rgb(t)).bg(theme::rgb(b))),
                };
                let dest = &mut buf[(ox + x, area.y + y)];
                dest.set_char(ch);
                dest.set_style(style);
            }
        }
    }
}

/// Where a player is mounted, short enough for a card: the volume, not the
/// music folder (`/Volumes/WALKMAN`, `E:\`, `adb 0123456`).
fn short_mount(path: &str) -> String {
    for scheme in ["adb://", "mtp://"] {
        if let Some(rest) = path.strip_prefix(scheme) {
            let id = rest.split('/').next().unwrap_or(rest);
            return format!("{} {id}", &scheme[..3]);
        }
    }
    let root = volume::volume_root(path);
    if root.is_empty() {
        path.to_string()
    } else {
        root
    }
}

fn device_card_lines(entry: &DeviceEntry, width: usize) -> Vec<Line<'static>> {
    let mut name = entry.name.clone();
    if entry.active {
        name.push_str(" ●");
    }
    let name_style = if entry.active {
        bold(terminal::OK)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let dim = if entry.device.is_some() {
        terminal::MUTED
    } else {
        terminal::FAINT
    };
    let (mount, space) = match &entry.device {
        Some(d) => {
            let path = if d.internal.is_empty() {
                &d.sd
            } else {
                &d.internal
            };
            let mut mount = short_mount(path);
            if !d.internal.is_empty() && !d.sd.is_empty() {
                mount.push_str(" + SD");
            }
            let mut space = Vec::new();
            if d.total > 0 {
                let used = share(d.total.saturating_sub(d.free), d.total);
                space = widgets::bar(&[(used, dim)], 8, dim);
                let free = format!(" {} free", format::human_size(d.free));
                space.push(Span::styled(free, fg(dim)));
            }
            (mount, space)
        }
        None if entry.reached => ("connected over Wi-Fi".to_string(), Vec::new()),
        None if entry.wifi => ("paired, not plugged in".to_string(), Vec::new()),
        None => ("not connected".to_string(), Vec::new()),
    };
    vec![
        Line::from(Span::styled(cut_start(&name, width), name_style)),
        Line::from(Span::styled(
            entry.label(),
            fg(if entry.device.is_some() {
                kind_accent(entry.kind)
            } else {
                terminal::FAINT
            }),
        )),
        Line::from(Span::styled(cut_start(&mount, width), fg(dim))),
        Line::from(space),
        if entry.music.is_empty() {
            Line::from(Span::styled("♪ whole library", fg(terminal::FAINT)))
        } else {
            Line::from(Span::styled(
                cut(&format!("♪ {}", entry.music), width),
                fg(AMBER),
            ))
        },
    ]
}

pub(super) fn draw_devices(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(area);
    draw_header(frame, chunks[0], app);
    let entries = device_entries(&app.config, app.drives.view());
    let here = |e: &&DeviceEntry| e.device.is_some() || e.reached;
    let connected = entries.iter().filter(here).count();
    let block = Block::default()
        .title(format!(
            " Players — {connected} connected, {} saved ",
            entries.len() - connected
        ))
        .title_bottom(Line::from(vec![
            Span::styled(" w ", fg(AMBER)),
            Span::raw("find a Walkman on Wi-Fi "),
        ]))
        .borders(Borders::ALL);
    let inner = block.inner(chunks[1]);
    frame.render_widget(block, chunks[1]);
    // Pictures only when the Devices screen is on top: never under a dialog.
    let pictures = IMAGE_PROTOCOL.get().is_some() && app.screen == Screen::Devices;
    let tiles = Tiles::fit(inner, entries.len(), pictures);
    // Too small for sprites: one line per player.
    let grid = tiles.map_or(
        tiles::Grid {
            cols: 1,
            rows: usize::from(inner.height),
        },
        |t| t.grid,
    );
    app.caches.devices_grid.set(grid);
    let pages = entries.len().div_ceil(grid.page());
    let here = entries.get(app.devices_idx.min(entries.len().saturating_sub(1)));
    let paired = here.is_some_and(|e| e.paired);
    draw_devices_keys(frame, chunks[2], app, (grid.rows > 1, pages > 1), paired);
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new("No players found. Plug in a Walkman or iPod and press r, or press w for a Walkman on Wi-Fi."),
            inner,
        );
        return;
    }
    let selected = app.devices_idx.min(entries.len() - 1);
    let page = selected / grid.page();
    let on_page = || {
        entries
            .iter()
            .enumerate()
            .skip(page * grid.page())
            .take(grid.page())
    };
    if pages > 1 {
        let margin = tiles.map_or(0, |t| t.margin);
        tiles::draw_arrows(frame, chunks[1], margin, page, pages);
        frame.render_widget(
            Line::from(format!(" page {}/{pages} ", page + 1)).right_aligned(),
            Rect {
                y: chunks[1].bottom().saturating_sub(1),
                height: 1,
                ..inner
            },
        );
    }
    let Some(tiles) = tiles else {
        let lines: Vec<Line> = on_page()
            .map(|(i, entry)| player_line(entry, i == selected))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    };
    for (slot, (i, entry)) in on_page().enumerate() {
        let card = tiles.place(inner, slot);
        draw_tile(frame, card, entry, i == selected, tiles.sprite, pictures);
    }
}

fn draw_devices_keys(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    (rows, pages): (bool, bool),
    paired: bool,
) {
    let mut hint = vec![
        Span::raw(if rows {
            " ←→↑↓ move"
        } else {
            " ←→ move"
        }),
        Span::raw(if pages { "   pgup/pgdn page" } else { "" }),
        Span::raw("   ⏎ use this player   c copy its music here"),
        Span::raw(if paired { "   f forget on Wi-Fi" } else { "" }),
        Span::raw("   r rescan   esc back"),
    ];
    if !app.toast.is_empty() {
        hint.push(Span::styled(format!("   {}", app.toast), fg(AMBER)));
    }
    frame.render_widget(Paragraph::new(Line::from(hint)), area);
}

/// A player on a screen too small for tiles.
fn player_line(e: &DeviceEntry, here: bool) -> Line<'static> {
    let icon = if e.kind == PlayerKind::Ipod {
        "◉"
    } else {
        "▮"
    };
    let marker = widgets::pointer(here);
    Line::from(vec![
        Span::raw(marker),
        Span::styled(
            format!("{icon} "),
            fg(if e.device.is_some() {
                kind_accent(e.kind)
            } else {
                terminal::FAINT
            }),
        ),
        Span::styled(
            format!("{}{}  ", e.name, if e.active { " ●" } else { "" }),
            if here {
                fg(terminal::HERE)
            } else {
                Style::default()
            },
        ),
        Span::styled(e.label(), fg(terminal::FAINT)),
    ])
}

/// A player's tile: its picture (or, where the terminal shows none, a sprite
/// `sprite` pixels high) over its name and what it is.
fn draw_tile(
    frame: &mut Frame,
    card: Rect,
    entry: &DeviceEntry,
    here: bool,
    sprite: usize,
    pictures: bool,
) {
    let border = if here {
        AMBER
    } else if entry.active {
        terminal::OK
    } else {
        terminal::FAINT
    };
    let card_block = widgets::border(border);
    let body = card_block.inner(card);
    frame.render_widget(card_block, card);
    let sprite_h = sprite as u16 / 2;
    let connected = entry.device.is_some();
    let art = sprites::picture(entry.kind, &entry.model);
    if pictures {
        // The PNG itself, as wide as its shape needs at this height.
        let cols = (f64::from(sprite_h) * sprites::aspect(art) / CELL_ASPECT.get())
            .round()
            .clamp(1.0, f64::from(body.width)) as u16;
        let placement = crate::termimg::Placement {
            image: image_id(art, connected),
            x: body.x + (body.width - cols) / 2,
            y: body.y,
            cols,
            rows: sprite_h,
        };
        PLACEMENTS.with_borrow_mut(|p| p.push((placement, art, connected)));
    } else {
        frame.render_widget(
            SpriteView {
                picture: art,
                connected,
                height: sprite,
            },
            Rect {
                height: sprite_h,
                ..body
            },
        );
    }
    let text = Rect {
        y: body.bottom() - tiles::TEXT_H,
        height: tiles::TEXT_H,
        ..body
    };
    frame.render_widget(
        Paragraph::new(device_card_lines(entry, text.width as usize)),
        text,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::draw;
    use crate::tui::testing::{devices_app, render};

    #[test]
    fn devices_c_copies_another_players_music_here() {
        use crate::selection::{Mode, Rule, Selection};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = devices_app();
        let chosen = Selection {
            mode: Mode::Chosen,
            include: vec![Rule::Artist {
                artist: "Bjork".into(),
            }],
            exclude: vec![],
            likes: false,
        };
        app.config
            .settings
            .devices
            .get_mut("cccc0003")
            .unwrap()
            .selection = chosen.clone();
        let entries = device_entries(&app.config, app.drives.view());
        let wm1a = entries.iter().position(|e| e.name == "WM1A").unwrap();
        assert_eq!(
            entries[wm1a].music, "chosen: 1 artist",
            "the card shows its music"
        );
        assert!(entries.iter().find(|e| e.active).unwrap().music.is_empty());
        // on the active player itself, c only explains
        app.devices_idx = entries.iter().position(|e| e.active).unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(
            app.screen == Screen::Devices && app.toast.contains("another player"),
            "{}",
            app.toast
        );
        // on another player, it asks first
        app.devices_idx = wm1a;
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.screen == Screen::Confirm);
        assert!(
            app.confirm.question.contains("WM1A (chosen: 1 artist)")
                && app.confirm.question.contains("Black Walkman"),
            "{}",
            app.confirm.question
        );
        assert_eq!(app.confirm.copy_from.as_deref(), Some("cccc0003"));
        // the copy itself (the app then saves sync.json, which a test must not)
        assert_eq!(
            copy_selection_from(&mut app.config, "cccc0003").as_deref(),
            Some("chosen: 1 artist")
        );
        assert_eq!(
            app.config.settings.active_profile().unwrap().selection,
            chosen
        );
    }

    #[test]
    fn devices_screen_lists_plugged_then_saved_players() {
        let app = devices_app();
        let entries = device_entries(&app.config, app.drives.view());
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Black Walkman", "IPOD", "WM1A"]);
        assert!(entries[0].active && entries[0].device.is_some());
        assert!(
            entries[1].key.is_none(),
            "new iPod has no saved profile yet"
        );
        assert!(entries[2].device.is_none(), "saved WM1A is not plugged in");

        let body = render(&app, 90, 30);
        assert!(body.contains("Players — 2 connected, 1 saved"), "{body}");
        assert!(body.contains("iPod · Rockbox"), "{body}");
        assert!(body.contains("NW-ZX300 · Cinder"), "{body}");
        assert!(body.contains("NW-WM1A · stock"), "{body}");
        assert!(body.contains("not connected"), "{body}");
        assert!(body.contains("Black Walkman ●"), "{body}");
        assert!(body.contains("/Volumes/WALKMAN + SD"), "{body}");
        assert!(body.contains("12.00 GB free"), "{body}");
        // Sprites are whole coloured cells: no half-block glyphs anywhere.
        assert!(!body.contains('▀') && !body.contains('▄'), "{body}");
        let backend = ratatui::backend::TestBackend::new(90, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let painted = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .filter(|c| matches!(c.bg, ratatui::style::Color::Rgb(..)))
            .count();
        assert!(painted > 500, "sprites drawn: {painted} cells");

        // A short terminal falls back to one line per player.
        let small = render(&app, 90, 12);
        assert!(small.contains("◉ IPOD"), "{small}");
        assert!(small.contains("▮ WM1A"), "{small}");
    }

    /// `devices_app` with this many players: three as there, the rest saved.
    fn many_players(n: usize) -> App {
        let mut app = devices_app();
        let saved = app.config.settings.devices["cccc0003"].clone();
        for i in 4..=n {
            let mut profile = saved.clone();
            profile.name = format!("Player {i:02}");
            let key = format!("eeee{i:04}");
            profile.internal_serial = key.clone();
            app.config.settings.devices.insert(key, profile);
        }
        app
    }

    #[test]
    fn more_than_four_players_wrap_and_more_than_eight_turn_a_page() {
        let window = |app: &App| {
            let (w, h) = crate::launch::WINDOW_SIZE;
            render(app, w, h)
        };
        let rows_of_tiles = |body: &str| body.lines().filter(|l| l.contains("┌──")).count();
        // the frame's own top border has a title, so only tiles count
        let four = window(&many_players(4));
        let eight = window(&many_players(8));
        assert_eq!(rows_of_tiles(&eight), rows_of_tiles(&four) + 1, "{eight}");
        for body in [&four, &eight] {
            assert!(!body.contains('►') && !body.contains('◄'), "{body}");
            assert!(!body.contains("page"), "{body}");
        }
        assert!(eight.contains("Player 08"), "{eight}");

        let mut app = many_players(11);
        let first = window(&app);
        assert!(first.contains('►') && !first.contains('◄'), "{first}");
        assert!(first.contains(" page 1/2 "), "{first}");
        assert!(first.contains("pgup/pgdn page"), "{first}");
        assert!(!first.contains("Player 11"), "{first}");
        app.handle_devices(KeyCode::PageDown);
        assert_eq!(app.devices_idx, 8);
        let second = window(&app);
        assert!(second.contains('◄') && !second.contains('►'), "{second}");
        assert!(second.contains(" page 2/2 "), "{second}");
        assert!(second.contains("Player 11"), "{second}");
        // back by row, onto the page before
        app.handle_devices(KeyCode::Up);
        assert_eq!(app.devices_idx, 4);

        // too small for tiles: the list turns its pages too
        app.devices_idx = 10;
        let list = render(&app, 90, 12);
        assert!(list.contains("▸ ▮ Player 11"), "{list}");
        assert!(list.contains('◄') && list.contains(" page 2/2 "), "{list}");
    }

    /// The saved WM1A (third card) is drawn whole, in greys bright enough to
    /// stand out from a dark terminal: no near-black rims that hide its shape.
    #[test]
    fn unplugged_player_sprite_is_whole_and_visible() {
        use ratatui::style::Color;
        let app = devices_app();
        // The window size the app asks for.
        let backend = ratatui::backend::TestBackend::new(140, 45);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let inner = ratatui::layout::Rect {
            x: 1,
            y: 2,
            width: 138,
            height: 41,
        };
        let tiles = Tiles::fit(inner, 3, false).unwrap();
        let px = tiles.sprite;
        assert_eq!(px, crate::sprites::ART_HEIGHT, "room for the large art");
        let (card_w, card_x) = (tiles.width, tiles.place(inner, 2).x);
        let mut columns = std::collections::BTreeSet::new();
        for y in 0..buf.area.height {
            for x in card_x..card_x + card_w {
                let cell = &buf[(x, y)];
                let sprite =
                    matches!(cell.symbol(), "▀" | "▄") || matches!(cell.bg, Color::Rgb(..));
                if !sprite {
                    continue;
                }
                columns.insert(x);
                for colour in [cell.fg, cell.bg] {
                    if let Color::Rgb(r, g, b) = colour {
                        let spread = r.max(g).max(b) - r.min(g).min(b);
                        assert!(spread < 60, "({x},{y}) not muted: {colour:?}");
                        assert!(r.max(g).max(b) >= 36, "({x},{y}) too dark: {colour:?}");
                    }
                }
            }
        }
        let width = crate::sprites::sprite_for(Picture::Wm1a, px).width();
        assert_eq!(columns.len(), width, "columns drawn: {columns:?}");
    }

    /// In a terminal that shows pictures, each card asks for its PNG, sized
    /// to its shape, and draws no text sprite under it; a dialog on top of
    /// the screen takes the pictures away.
    #[test]
    fn picture_terminals_get_the_pngs() {
        let mut app = devices_app();
        IMAGE_PROTOCOL.set(Some(crate::termimg::Protocol::Kitty));
        PLACEMENTS.with_borrow_mut(Vec::clear);
        let body = render(&app, 120, 40);
        let placed = PLACEMENTS.take();
        let shown: Vec<(Picture, bool)> = placed.iter().map(|(_, p, c)| (*p, *c)).collect();
        // The Cinder NW-ZX300 gets the ZX picture.
        assert_eq!(
            shown,
            [
                (Picture::Zx500, true),
                (Picture::Ipod, true),
                (Picture::Wm1a, false)
            ]
        );
        let ids: std::collections::HashSet<u32> = placed.iter().map(|p| p.0.image).collect();
        assert_eq!(ids.len(), 3);
        for (p, picture, _) in &placed {
            assert!(
                p.rows > crate::sprites::ART_HEIGHT as u16 / 2,
                "{picture:?}: bigger than text art"
            );
            let ratio = f64::from(p.cols) * 0.5 / f64::from(p.rows);
            assert!(
                (ratio - crate::sprites::aspect(*picture)).abs() < 0.1,
                "{picture:?}: {ratio}"
            );
        }
        assert!(
            !body.contains('▀') && !body.contains('▄'),
            "no text sprites: {body}"
        );

        app.overlay_parent = Screen::Devices;
        app.screen = Screen::Confirm;
        let _ = render(&app, 120, 40);
        assert!(PLACEMENTS.take().is_empty(), "no pictures under a dialog");
        IMAGE_PROTOCOL.set(None);
    }

    /// A plugged-in iPod shows as an iPod even if its saved profile was
    /// left with another kind (and so does any kind its files prove).
    #[test]
    fn plugged_in_ipod_card_trusts_its_marker() {
        use crate::walkman::DetectedDevice;
        let mut app = devices_app();
        let profile = app.config.settings.devices.get_mut("aaaa0001").unwrap();
        profile.device_kind = PlayerKind::Android;
        app.config.detected[0].kind = PlayerKind::Ipod;
        app.config.detected[0].evident_kind = Some(PlayerKind::Ipod);
        let entries = device_entries(&app.config, app.drives.view());
        assert_eq!(entries[0].kind, PlayerKind::Ipod);
        // With no marker to prove a kind, the profile's kind still wins.
        app.config.detected[0] = DetectedDevice {
            kind: PlayerKind::Cinder,
            evident_kind: None,
            ..app.config.detected[0].clone()
        };
        assert_eq!(
            device_entries(&app.config, app.drives.view())[0].kind,
            PlayerKind::Android
        );
    }
}
