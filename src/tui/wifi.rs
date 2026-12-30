//! Finding a Walkman that runs musicOS on Wi-Fi, and pairing with it. A popup
//! over the Devices screen, with a thread of its own, so that Esc stops it at
//! any time.
//!
//! What is saved: the token with the other secrets, as soon as there is one,
//! and in the player's profile its serial and address (`musicos::saved`).
//! After it, the player in use is looked at anew: over Wi-Fi if it is this one.
//! The last page says what still needs its cable.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::{App, Screen};
use crate::credentials::{walkman_field, Credentials};
use crate::musicos::client::Kind;
use crate::musicos::pair::{self, Wish};
use crate::musicos::{find, saved, Found, Token};
use crate::settings::PromptKind;
use crate::ui::text::wrap;
use crate::ui::theme::{fg, AMBER, MUTED, RED, TEXT, YELLOW};
use crate::ui::widgets;
use crate::util::clock;

/// Which Walkman is wanted.
#[derive(Clone)]
pub(super) enum Want {
    /// Any that is here.
    Around,
    /// The one at an address the user typed.
    At(String),
    /// A saved one, wherever it is now.
    Saved {
        serial: String,
        last: String,
    },
    Found(Found),
}

enum Step {
    Working(String),
    /// The token is being saved. It can take a while, if 1Password asks the
    /// user, and is not left halfway.
    Saving(&'static str),
    /// Those found, to choose from.
    Players(Vec<Found>),
    /// The user has to approve the app on this page.
    Code {
        page: String,
        code: String,
        asked: Instant,
        lasts: Duration,
        /// It was paired before.
        again: bool,
    },
    /// Paired, and it may be one of these saved players.
    Same(Found, Vec<Same>),
    Done(Vec<String>),
    Failed(String),
}

/// A saved player it may be.
#[derive(Clone)]
struct Same {
    key: String,
    /// It gets the music that was chosen over Wi-Fi, in place of its own.
    wifi_music: bool,
}

/// Esc and the saving of a token exclude each other: the first one counts. A
/// token is given once, and nobody would know of one that was not kept.
#[derive(Default)]
struct Turn(AtomicU8);

impl Turn {
    const STOPPED: u8 = 1;
    const SAVING: u8 = 2;

    fn take(&self, what: u8) -> bool {
        let order = Ordering::SeqCst;
        self.0.compare_exchange(0, what, order, order).is_ok()
    }

    fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst) == Self::STOPPED
    }
}

/// What the thread tells.
enum News {
    Step(Step),
    /// The player lets the app in. With the accounts, when its token is new.
    In(Found, Option<Box<Credentials>>),
}

pub(super) struct Wifi {
    step: Step,
    here: usize,
    want: Want,
    /// Where Esc and the last page lead.
    back: Screen,
    news: Receiver<News>,
    turn: Arc<Turn>,
    files: Files,
}

/// Where the outcome is saved.
#[derive(Clone)]
struct Files {
    settings: PathBuf,
    credentials: PathBuf,
}

impl Files {
    fn usual() -> Self {
        Self {
            settings: crate::paths::settings_path(),
            credentials: Credentials::path(),
        }
    }
}

impl App {
    /// Opens the popup and starts looking.
    pub(super) fn open_wifi(&mut self, want: Want, back: Screen) {
        self.start_wifi(want, back, Files::usual());
    }

    fn start_wifi(&mut self, want: Want, back: Screen, files: Files) {
        self.toast.clear();
        // whoever said no to the keychain before may say yes now
        crate::secrets::forget_trouble();
        let (tell, news) = mpsc::channel();
        let turn = Arc::new(Turn::default());
        let work = Work {
            creds: self.config.credentials.clone(),
            file: files.credentials.clone(),
            tell,
            turn: Arc::clone(&turn),
        };
        let wanted = want.clone();
        std::thread::spawn(move || work.run(wanted));
        self.wifi = Some(Wifi {
            step: Step::Working(want.looking()),
            here: 0,
            want,
            back,
            news,
            turn,
            files,
        });
        self.screen = Screen::Wifi;
    }

    fn close_wifi(&mut self) {
        if let Some(wifi) = self.wifi.take() {
            wifi.turn.take(Turn::STOPPED);
            self.screen = wifi.back;
            match wifi.step {
                Step::Same(player, _) => {
                    self.toast = format!(
                        "{} is paired but not saved: find it again and answer",
                        player.model
                    );
                }
                Step::Done(_) => {
                    let player = self.config.settings.active_profile();
                    if player.is_some_and(|p| !p.wifi_serial.is_empty()) {
                        self.rescan();
                    }
                }
                Step::Working(_)
                | Step::Saving(_)
                | Step::Players(_)
                | Step::Code { .. }
                | Step::Failed(_) => {}
            }
        }
    }

    /// Takes in what the thread found. Called before every frame.
    pub(super) fn poll_wifi(&mut self) {
        while let Some(wifi) = self.wifi.as_mut() {
            match wifi.news.try_recv() {
                Ok(News::Step(step)) => (wifi.step, wifi.here) = (step, 0),
                Ok(News::In(player, creds)) => {
                    let again = creds.is_none();
                    if let Some(creds) = creds {
                        self.config.credentials = *creds;
                    }
                    self.let_in(player, again);
                }
                Err(_) => return,
            }
        }
    }

    fn let_in(&mut self, player: Found, known: bool) {
        let Some(wifi) = self.wifi.as_mut() else {
            return;
        };
        let settings = &self.config.settings;
        // one chosen from the saved ones is not asked about again
        let asked = !matches!(wifi.want, Want::Saved { .. });
        if asked && saved::worth_asking(settings, &player) {
            let mut could = Vec::new();
            for key in saved::could_be(settings, &player.model) {
                let own = saved::has_own_music(settings, &player.serial, &key);
                for wifi_music in [false, true] {
                    if own || !wifi_music {
                        let key = key.clone();
                        could.push(Same { key, wifi_music });
                    }
                }
            }
            (wifi.step, wifi.here) = (Step::Same(player, could), 0);
        } else {
            self.keep_wifi(&player, None, known);
        }
    }

    /// Saves the player, as the saved one `same` or as its own.
    fn keep_wifi(&mut self, player: &Found, same: Option<&Same>, known: bool) {
        let Some(wifi) = self.wifi.as_mut() else {
            return;
        };
        let before = self.config.settings.clone();
        let settings = &mut self.config.settings;
        if let Some(same) = same.filter(|s| s.wifi_music) {
            saved::take_music(settings, &player.serial, &same.key);
        }
        let key = saved::remember(settings, player, same.map(|s| s.key.as_str()));
        if let Err(e) = self.config.settings.save_to(&wifi.files.settings) {
            self.config.settings = before;
            wifi.step = Step::Failed(format!("Could not save sync.json: {e}"));
            return;
        }
        crate::musicos::player::expect(&player.serial);
        let name = &self.config.settings.devices[&key].name;
        let (model, address) = (&player.model, &player.address);
        let who = match name == model {
            true => model.clone(),
            false => format!("{name} ({model})"),
        };
        wifi.step = Step::Done(vec![
            match known {
                true => format!("{who} answers at {address}, and still lets the app in."),
                false => format!("{who} is paired. It is at {address} now; the app finds it again when that changes."),
            },
            "An approval lasts 30 days. After that the app asks for a new one.".into(),
            BY_CABLE.into(),
        ]);
    }

    pub(super) fn handle_wifi(&mut self, code: KeyCode) {
        let Some(wifi) = self.wifi.as_mut() else {
            self.screen = Screen::Devices;
            return;
        };
        let choices = match &wifi.step {
            Step::Players(players) => players.len(),
            // and none of them
            Step::Same(_, could) => could.len() + 1,
            Step::Working(_)
            | Step::Saving(_)
            | Step::Code { .. }
            | Step::Done(_)
            | Step::Failed(_) => 0,
        };
        let can_type = matches!(wifi.step, Step::Players(_) | Step::Failed(_));
        match code {
            _ if matches!(wifi.step, Step::Saving(_)) => {}
            // approved just now: what comes of it follows
            KeyCode::Esc | KeyCode::Char('q')
                if matches!(wifi.step, Step::Working(_) | Step::Code { .. })
                    && !wifi.turn.take(Turn::STOPPED) => {}
            KeyCode::Esc | KeyCode::Char('q') => self.close_wifi(),
            KeyCode::Up => wifi.here = wifi.here.saturating_sub(1),
            KeyCode::Down => wifi.here = (wifi.here + 1).min(choices.saturating_sub(1)),
            KeyCode::Char('t') if can_type => {
                let back = wifi.back;
                self.close_wifi();
                // Esc there leads back to where the popup would have
                self.screen = back;
                self.prompt(ADDRESS, PromptKind::WalkmanAddress);
            }
            KeyCode::Char('r') if can_type => {
                let (want, back, files) = (wifi.want.clone(), wifi.back, wifi.files.clone());
                self.start_wifi(want, back, files);
            }
            KeyCode::Enter => match &wifi.step {
                Step::Players(players) => {
                    if let Some(player) = players.get(wifi.here).cloned() {
                        let (back, files) = (wifi.back, wifi.files.clone());
                        self.start_wifi(Want::Found(player), back, files);
                    }
                }
                Step::Same(player, could) => {
                    let (player, same) = (player.clone(), could.get(wifi.here).cloned());
                    self.keep_wifi(&player, same.as_ref(), false);
                }
                Step::Done(_) | Step::Failed(_) => self.close_wifi(),
                Step::Working(_) | Step::Saving(_) | Step::Code { .. } => {}
            },
            _ => {}
        }
    }
}

const BY_CABLE: &str =
    "Music, playlists and likes sync over Wi-Fi. Scrobbles and AudioMuse mixes still need its cable, and it is faster for a first sync.";
const ADDRESS: &str =
    "Address of the Walkman, such as 192.168.1.20. Settings > Web & Sync Service on it shows it";

impl Want {
    fn looking(&self) -> String {
        match self {
            Want::Around => "Looking for Walkmans on this network".into(),
            Want::At(address) => format!("Looking for a Walkman at {address}"),
            Want::Saved { .. } => "Looking for this Walkman on the network".into(),
            Want::Found(player) => format!("Asking the {}", player.model),
        }
    }
}

/// The thread's side.
struct Work {
    creds: Credentials,
    file: PathBuf,
    tell: Sender<News>,
    turn: Arc<Turn>,
}

impl Work {
    fn run(mut self, want: Want) {
        let news = match self.find(want) {
            Ok(Some(player)) => self.enter(player),
            Ok(None) => return,
            Err(why) => Err(why),
        };
        let _ = match news {
            Ok(Some(news)) => self.tell.send(news),
            Ok(None) => return,
            Err(why) => self.tell.send(News::Step(Step::Failed(why))),
        };
    }

    fn stopped(&self) -> bool {
        self.turn.stopped()
    }

    fn step(&self, step: Step) {
        let _ = self.tell.send(News::Step(step));
    }

    /// The player wanted. `None`: the user chooses from those found.
    fn find(&self, want: Want) -> Result<Option<Found>, String> {
        let found = match want {
            Want::Around => {
                let players = find::around().map_err(|t| format!("{t}. {}", hints()))?;
                self.step(Step::Players(players));
                return Ok(None);
            }
            Want::At(address) => Found::at(&address),
            Want::Saved { serial, last } => find::locate(&serial, &last),
            Want::Found(player) => return Ok(Some(player)),
        };
        found.map(Some).map_err(|t| match t.kind {
            Kind::Away => format!("{}. {}", first_big(&t.text), hints()),
            _ => first_big(&t.text),
        })
    }

    /// Uses the token there is, or asks for one, which the user has to approve.
    /// `None`: stopped, and nothing was left behind.
    fn enter(&mut self, player: Found) -> Result<Option<News>, String> {
        let serial = player.serial.clone();
        let mut again = false;
        let token = self.creds.walkman_token(&serial);
        if let Some(token) = token.map_err(|e| format!("Its token cannot be read: {e}"))? {
            let client = player.clone().sign_in(&serial, Token::new(token));
            match client.and_then(|c| c.storages()) {
                Ok(_) => return Ok(Some(News::In(player, None))),
                Err(t) if t.kind == Kind::SignedOut => again = true,
                Err(t) => return Err(first_big(&t.text)),
            }
        }
        let request = pair::ask(&player, Wish::Sync).map_err(|t| first_big(&t.text))?;
        self.step(Step::Code {
            page: request.page.clone(),
            code: request.code.clone(),
            asked: Instant::now(),
            lasts: request.left(),
            again,
        });
        let token = loop {
            if self.stopped() {
                return Ok(None);
            }
            match request.look(&player) {
                Ok(Some(token)) => break token,
                Ok(None) => self.pause(),
                Err(t) => return Err(format!("Not paired: {t}.")),
            }
        };
        // nobody would know of a token that was not saved, valid for 30 days
        let sign_out = |token: Token| {
            let client = player.clone().sign_in(&serial, token);
            client.and_then(|c| c.sign_out()).is_ok()
        };
        if !self.turn.take(Turn::SAVING) {
            sign_out(token);
            return Ok(None);
        }
        let store = self.creds.place.store.name();
        self.step(Step::Saving(store));
        let field = walkman_field(&serial);
        let kept = save_token(&mut self.creds, &self.file, &field, token.secret());
        if let Err(why) = kept {
            let left = match sign_out(token) {
                true => "The Walkman was told to forget it.",
                false => "The Walkman still has it: withdraw it on its page.",
            };
            return Err(format!("The approval could not be saved: {why}. {left}"));
        }
        let creds = Box::new(self.creds.clone());
        Ok(Some(News::In(player, Some(creds))))
    }

    /// Between two looks, without keeping Esc waiting.
    fn pause(&self) {
        let pause = match cfg!(test) {
            true => Duration::from_millis(5),
            false => pair::PAUSE,
        };
        let until = Instant::now() + pause;
        while Instant::now() < until && !self.stopped() {
            std::thread::sleep(Duration::from_millis(50).min(pause));
        }
    }
}

fn save_token(
    creds: &mut Credentials,
    file: &Path,
    field: &str,
    token: &str,
) -> Result<(), String> {
    creds
        .store_in(file, field, token)
        .map_err(|e| e.to_string())
}

/// Why a Walkman may not be found.
fn hints() -> &'static str {
    if cfg!(target_os = "macos") {
        "On the Walkman, Settings > Web & Sync Service has to be on LAN, and both have to be on the same network. If they are, macOS may be blocking the terminal app this runs in, and then typing the address does not help either: turn that app on in System Settings > Privacy & Security > Local Network, then quit it and open it again."
    } else {
        "On the Walkman, Settings > Web & Sync Service has to be on LAN, and both have to be on the same network. A firewall on this computer can also hide it: type its address instead."
    }
}

fn first_big(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        // not a path or an address
        Some(first) if first.is_alphabetic() => {
            first.to_uppercase().collect::<String>() + letters.as_str()
        }
        _ => text.to_string(),
    }
}

pub(super) fn draw_wifi(frame: &mut Frame, area: Rect, app: &App) {
    let Some(wifi) = &app.wifi else {
        return;
    };
    let w = area.width.saturating_sub(4).min(76);
    let room = usize::from(w.saturating_sub(4));
    let mut words: Vec<(String, Style)> = Vec::new();
    let mut say = |text: &str, color: Color| words.push((text.to_string(), fg(color)));
    let mut accent = AMBER;
    let mut choices: Vec<String> = Vec::new();
    let keys: &[(&str, &str)] = match &wifi.step {
        Step::Working(what) => {
            let dots = ".".repeat((clock::ms() / 400 % 4) as usize);
            say(&format!("{what}{dots}"), TEXT);
            &[("esc", "stop")]
        }
        Step::Saving(store) => {
            say(&format!("Saving the approval in {store}"), TEXT);
            &[]
        }
        Step::Players(players) if players.is_empty() => {
            say("No Walkman running musicOS was found.", TEXT);
            say(hints(), MUTED);
            &[
                ("t", "type its address"),
                ("r", "look again"),
                ("esc", "back"),
            ]
        }
        Step::Players(players) => {
            say("Which one?", TEXT);
            let line = |p: &Found| format!("{}  {}  at {}", p.model, p.serial, p.address);
            choices = players.iter().map(line).collect();
            &[
                ("⏎", "pair"),
                ("t", "type an address"),
                ("r", "look again"),
                ("esc", "back"),
            ]
        }
        Step::Code {
            page,
            code,
            asked,
            lasts,
            again,
        } => {
            if *again {
                say(
                    "The Walkman no longer lets the app in: 30 days are over, or the approval was withdrawn. Pair again:",
                    YELLOW,
                );
            }
            say("1. Open this page in a browser:", TEXT);
            say(page, AMBER);
            say(
                &format!("2. Check that it shows {code}, and allow read, write and delete."),
                TEXT,
            );
            say("3. If the Walkman asks too, tap Approve on it.", TEXT);
            let left = lasts.saturating_sub(clock::since(*asked)).as_secs();
            say(
                &format!("Waiting: {}:{:02} left. The connection is not encrypted, so pair on your home network only.", left / 60, left % 60),
                MUTED,
            );
            &[("esc", "cancel")]
        }
        Step::Same(player, could) => {
            say(
                &format!("Is this {} a player you synced by cable?", player.model),
                TEXT,
            );
            let settings = &app.config.settings;
            let two = could.iter().any(|same| same.wifi_music);
            say(
                match two {
                    true => "Then it keeps its settings. You also chose music for it over Wi-Fi: say which music stays.",
                    false => "Then it keeps its chosen music and settings.",
                },
                MUTED,
            );
            let line = |same: &Same| {
                let p = &settings.devices[&same.key];
                if !same.wifi_music {
                    return format!("Yes, {}  ({})", p.name, p.selection.summary());
                }
                let of_wifi = saved::key_of(settings, &player.serial);
                let music = of_wifi.map(|key| settings.devices[&key].selection.summary());
                let music = music.unwrap_or_default();
                format!("Yes, {}, with the music from Wi-Fi  ({music})", p.name)
            };
            choices = could.iter().map(line).collect();
            choices.push("No, it is another one".into());
            &[("⏎", "choose"), ("esc", "decide later")]
        }
        Step::Done(words) => {
            for (i, word) in words.iter().enumerate() {
                say(word, if i == 0 { TEXT } else { MUTED });
            }
            &[("⏎", "close")]
        }
        Step::Failed(why) => {
            accent = RED;
            say(why, TEXT);
            &[
                ("r", "try again"),
                ("t", "type its address"),
                ("esc", "back"),
            ]
        }
    };
    let mut lines: Vec<Line> = Vec::new();
    for (text, style) in &words {
        let wrapped = wrap(text, room).into_iter();
        lines.extend(wrapped.map(|l| Line::styled(l, *style)));
        lines.push(Line::default());
    }
    for (i, choice) in choices.iter().enumerate() {
        let here = i == wifi.here;
        let color = if here { AMBER } else { TEXT };
        let text = format!("{}{choice}", widgets::pointer(here));
        lines.push(Line::styled(crate::ui::text::cut(&text, room), fg(color)));
    }
    if !choices.is_empty() {
        lines.push(Line::default());
    }
    // the keys, and the border
    let size = (w, lines.len() as u16 + 3);
    let inside = widgets::popup(frame, area, size, "Walkman on Wi-Fi", accent);
    frame.render_widget(Paragraph::new(lines), inside);
    widgets::popup_keys(frame, inside, keys);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::musicos::stand_in::{Fault, StandIn};
    use crate::player::PlayerKind;
    use crate::tui::testing::{render, settings_app};
    use crate::walkman::{DeviceProfile, SyncSettings};

    const ASK: &str = "POST /api/v1/auth/agent/request";

    /// An app with one Zune, whose files are in a folder of the test's own.
    struct Home {
        app: App,
        dir: tempfile::TempDir,
    }

    impl Home {
        fn new() -> Self {
            let mut app = settings_app(PlayerKind::Zune);
            app.config.settings.devices.clear();
            // nothing plugged into this computer is looked for
            app.config.settings.auto_detect_drives = false;
            app.screen = Screen::Devices;
            let dir = tempfile::tempdir().unwrap();
            Self { app, dir }
        }

        fn files(&self) -> Files {
            Files {
                settings: self.dir.path().join("sync.json"),
                credentials: self.dir.path().join("credentials.json"),
            }
        }

        fn want(&mut self, want: Want) {
            let files = self.files();
            self.app.start_wifi(want, Screen::Devices, files);
        }

        /// Runs until the popup shows what `is` accepts.
        fn until(&mut self, is: fn(&Step) -> bool) {
            let started = Instant::now();
            loop {
                self.app.poll_wifi();
                let step = &self.app.wifi.as_ref().expect("open").step;
                if is(step) {
                    return;
                }
                let late = started.elapsed() > Duration::from_secs(20);
                assert!(!late, "{}", render(&self.app, 100, 30));
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn done(&mut self) {
            self.until(|s| matches!(s, Step::Done(_) | Step::Failed(_)));
            let step = &self.app.wifi.as_ref().unwrap().step;
            assert!(matches!(step, Step::Done(_)), "{}", self.shown());
        }

        fn failed(&mut self) -> String {
            self.until(|s| matches!(s, Step::Done(_) | Step::Failed(_)));
            match &self.app.wifi.as_ref().unwrap().step {
                Step::Failed(why) => why.clone(),
                _ => panic!("{}", self.shown()),
            }
        }

        fn shown(&self) -> String {
            render(&self.app, 100, 30)
        }

        /// Waits for the look at the player that follows the last page.
        fn looked(&mut self) {
            let started = Instant::now();
            while self.app.busy {
                self.app.poll_task();
                assert!(started.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// The app is closed, and opened again.
        fn restart(&mut self) {
            let files = self.files();
            let mut app = settings_app(PlayerKind::Zune);
            app.config.settings = SyncSettings::load_from(&files.settings);
            app.config.credentials = Credentials::load_from(&files.credentials).unwrap();
            app.screen = Screen::Devices;
            self.app = app;
        }

        fn saved_one(&self) -> Want {
            let mut devices = self.app.config.settings.devices.values();
            let p = devices.find(|p| !p.wifi_serial.is_empty()).unwrap();
            Want::Saved {
                serial: p.wifi_serial.clone(),
                last: p.wifi_address.clone(),
            }
        }

        fn token(&self) -> Option<String> {
            let creds = Credentials::load_from(&self.files().credentials).unwrap();
            creds.walkman_token(StandIn::SERIAL).unwrap()
        }
    }

    fn sync_file(home: &Home) -> String {
        std::fs::read_to_string(home.files().settings).unwrap()
    }

    fn times(player: &StandIn, request: &str) -> usize {
        player.asked().iter().filter(|a| *a == request).count()
    }

    #[test]
    fn a_walkman_is_paired_and_still_is_after_a_restart() {
        let player = StandIn::new(Fault::None);
        let mut home = Home::new();
        home.want(Want::At(player.address.clone()));
        home.done();
        assert_eq!(home.token().as_deref(), Some(StandIn::token().secret()));
        assert_eq!(
            player.wished(),
            serde_json::json!(["read", "write", "delete"])
        );
        let shown = home.shown();
        assert!(shown.contains("NW-ZX300A is paired"), "{shown}");
        assert!(shown.contains("still need its cable"), "{shown}");
        home.app.handle_wifi(KeyCode::Enter);
        assert!(home.app.wifi.is_none());
        home.looked();
        assert!(home.app.screen == Screen::Devices);
        // it is the player in use, and can be read at once
        let config = &home.app.config;
        assert_eq!(config.internal_drive(), "musicos://ab12cd/internal");
        let shown = home.shown();
        assert!(shown.contains("connected over Wi-Fi"), "{shown}");
        assert!(shown.contains("1 connected, 0 saved"), "{shown}");
        assert!(!sync_file(&home).contains("musicos://"));
        let shown = home.shown();
        assert!(shown.contains("NW-ZX300A · Wi-Fi"), "{shown}");
        // the token is in one file only
        let sync = std::fs::read_to_string(home.files().settings).unwrap();
        assert!(!sync.contains(StandIn::token().secret()), "{sync}");

        home.restart();
        home.want(home.saved_one());
        home.done();
        assert!(home.shown().contains("still lets the app in"));
        assert_eq!(times(&player, ASK), 1, "it is not asked a second time");
        assert!(!player.asked().iter().any(|a| a.contains("uploads")));
    }

    #[test]
    fn a_refused_token_leads_to_pairing_again() {
        let player = StandIn::new(Fault::None);
        let mut home = Home::new();
        let files = home.files();
        let field = walkman_field(StandIn::SERIAL);
        let creds = &mut home.app.config.credentials;
        creds
            .store_in(&files.credentials, &field, "wmk_old")
            .unwrap();
        home.want(Want::At(player.address.clone()));
        home.until(|s| !matches!(s, Step::Working(_)));
        home.done();
        assert_eq!(times(&player, ASK), 1);
        assert_eq!(home.token().as_deref(), Some(StandIn::token().secret()));
    }

    #[test]
    fn refused_on_the_walkman_nothing_is_saved() {
        for fault in [Fault::Denied, Fault::FewerScopes] {
            let player = StandIn::new(fault);
            let mut home = Home::new();
            home.want(Want::At(player.address.clone()));
            let why = home.failed();
            assert!(why.starts_with("Not paired"), "{why}");
            assert_eq!(home.token(), None);
            assert!(!home.files().settings.exists());
        }
    }

    #[test]
    fn a_token_that_cannot_be_saved_is_given_back() {
        let player = StandIn::new(Fault::None);
        let mut home = Home::new();
        std::fs::write(home.files().credentials, "damaged").unwrap();
        home.want(Want::At(player.address.clone()));
        let why = home.failed();
        assert!(why.contains("told to forget it"), "{why}");
        assert_eq!(times(&player, "POST /api/v1/auth/logout"), 1);
        assert!(!home.files().settings.exists());
    }

    #[test]
    fn esc_stops_and_leaves_nothing() {
        let player = StandIn::new(Fault::Undecided);
        let mut home = Home::new();
        home.want(Want::At(player.address.clone()));
        home.until(|s| matches!(s, Step::Code { .. }));
        assert!(home.shown().contains("12345678"));
        home.app.handle_wifi(KeyCode::Esc);
        assert!(home.app.screen == Screen::Devices && home.app.wifi.is_none());
        std::thread::sleep(Duration::from_millis(200));
        let looks = player.asked().len();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(player.asked().len(), looks, "it still asks");
        assert_eq!(home.token(), None);
        assert!(!home.files().settings.exists());
    }

    #[test]
    fn the_user_says_which_saved_player_it_is() {
        for (down, players) in [(0, 1), (1, 2)] {
            let player = StandIn::new(Fault::None);
            let mut home = Home::new();
            let settings = &mut home.app.config.settings;
            settings.devices.insert(
                "aaaa0001".into(),
                DeviceProfile {
                    name: "Black Walkman".into(),
                    internal_serial: "aaaa0001".into(),
                    ..DeviceProfile::default()
                },
            );
            home.want(Want::At(player.address.clone()));
            home.until(|s| matches!(s, Step::Same(..)));
            assert!(home.shown().contains("Yes, Black Walkman"));
            // the token is safe whatever the user does now
            assert!(home.token().is_some());
            for _ in 0..down {
                home.app.handle_wifi(KeyCode::Down);
            }
            home.app.handle_wifi(KeyCode::Enter);
            home.done();
            let devices = &home.app.config.settings.devices;
            assert_eq!(devices.len(), players);
            assert_eq!(devices["aaaa0001"].wifi_serial.is_empty(), down == 1);
        }
    }

    #[test]
    fn the_user_says_whose_music_stays() {
        for down in [0, 1] {
            let player = StandIn::new(Fault::None);
            let mut home = Home::new();
            home.want(Want::At(player.address.clone()));
            home.done();
            home.app.handle_wifi(KeyCode::Enter);
            home.looked();
            // music is chosen, and then it is plugged in
            let settings = &mut home.app.config.settings;
            let wifi = settings.active_profile_mut();
            wifi.selection.mode = crate::selection::Mode::Chosen;
            let chosen = wifi.selection.clone();
            settings.devices.insert(
                "aaaa0001".into(),
                DeviceProfile {
                    name: "Black Walkman".into(),
                    internal_serial: "aaaa0001".into(),
                    ..DeviceProfile::default()
                },
            );
            home.want(Want::At(player.address.clone()));
            home.until(|s| matches!(s, Step::Same(..)));
            assert!(home.shown().contains("with the music from Wi-Fi"));
            for _ in 0..down {
                home.app.handle_wifi(KeyCode::Down);
            }
            home.app.handle_wifi(KeyCode::Enter);
            home.done();
            let devices = &home.app.config.settings.devices;
            assert_eq!(devices.len(), 1);
            assert_eq!(devices["aaaa0001"].selection == chosen, down == 1);
        }
    }

    #[test]
    fn esc_and_saving_the_token_exclude_each_other() {
        let player = StandIn::new(Fault::Undecided);
        let mut home = Home::new();
        home.want(Want::At(player.address.clone()));
        home.until(|s| matches!(s, Step::Code { .. }));
        // the approval came, and the screen does not know it yet
        assert!(home.app.wifi.as_ref().unwrap().turn.take(Turn::SAVING));
        home.app.handle_wifi(KeyCode::Esc);
        assert!(home.app.wifi.is_some(), "what comes of it is awaited");

        let turn = Turn::default();
        assert!(turn.take(Turn::STOPPED));
        assert!(!turn.take(Turn::SAVING) && turn.stopped());
    }

    #[test]
    fn found_players_are_chosen_from() {
        let player = StandIn::new(Fault::None);
        let mut home = Home::new();
        // nothing is looked for in tests
        home.want(Want::Around);
        home.until(|s| matches!(s, Step::Players(p) if p.is_empty()));
        assert!(home.shown().contains("No Walkman running musicOS"));
        let found = Found::at(&player.address).unwrap();
        home.app.wifi.as_mut().unwrap().step = Step::Players(vec![found]);
        home.app.handle_wifi(KeyCode::Enter);
        home.done();
        home.app.handle_wifi(KeyCode::Enter);

        home.want(Want::Around);
        home.until(|s| matches!(s, Step::Players(_)));
        home.app.handle_wifi(KeyCode::Char('t'));
        assert!(home.app.screen == Screen::Prompt && home.app.wifi.is_none());
        assert!(home.app.prompt.kind == PromptKind::WalkmanAddress);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn screens_look_wifi() {
        let stopped = clock::stop();
        let mut home = Home::new();
        let player = Found::made_up("NW-ZX300A", "ab12cd", "192.168.1.20");
        let other = Found::made_up("NW-WM1A", "0c44e1", "192.168.1.31");
        let mut p = DeviceProfile {
            name: "Night Walkman".into(),
            internal_serial: "demo0001".into(),
            ..DeviceProfile::default()
        };
        home.app
            .config
            .settings
            .devices
            .insert("demo0001".into(), p.clone());
        p.name = "NW-WM1A".into();
        p.model = "NW-WM1A".into();
        p.internal_serial.clear();
        p.wifi_serial = "0c44e1".into();
        home.app
            .config
            .settings
            .devices
            .insert("musicos-0c44e1".into(), p);
        let steps = [
            ("none", Step::Players(vec![])),
            ("found", Step::Players(vec![other, player.clone()])),
            (
                "code",
                Step::Code {
                    page: "http://192.168.1.20:8080/pair-agent?code=12345678".into(),
                    code: "12345678".into(),
                    asked: stopped.now,
                    lasts: Duration::from_secs(272),
                    again: true,
                },
            ),
            (
                "same",
                Step::Same(
                    player,
                    vec![Same {
                        key: "demo0001".into(),
                        wifi_music: false,
                    }],
                ),
            ),
        ];
        home.want(Want::At("tests-look-up-no-names".into()));
        for (name, step) in steps {
            home.app.wifi.as_mut().unwrap().step = step;
            crate::ui::snapshot::check(&format!("wifi-{name}"), crate::ui::snapshot::SMALL, |f| {
                crate::tui::draw(f, &home.app)
            });
        }
    }

    impl Home {
        /// `f` on the player that is paired, and yes.
        fn forget(&mut self, player: &StandIn) {
            let files = self.files();
            self.app.screen = Screen::Devices;
            let key = saved::key_of(&self.app.config.settings, &player.serial).unwrap();
            self.app.ask_to_forget(&key);
            assert!(self.app.screen == Screen::Confirm, "{}", self.app.toast);
            let going = self.app.confirm.forget.as_mut().unwrap();
            (going.settings, going.credentials) = (files.settings, files.credentials);
            self.app.handle_key(crossterm::event::KeyEvent::new(
                KeyCode::Char('y'),
                crossterm::event::KeyModifiers::NONE,
            ));
            self.looked();
        }

        fn token_of(&self, player: &StandIn) -> Option<String> {
            let creds = Credentials::load_from(&self.files().credentials).unwrap();
            creds.walkman_token(&player.serial).unwrap()
        }

        fn pair(&mut self, player: &StandIn) {
            self.want(Want::At(player.address.clone()));
            self.done();
            self.app.handle_wifi(KeyCode::Enter);
            self.looked();
        }
    }

    #[test]
    fn a_forgotten_walkman_leaves_nothing_here_or_there() {
        let player = StandIn::own(Fault::None);
        let mut home = Home::new();
        home.pair(&player);
        assert!(home.token_of(&player).is_some());
        let key = saved::key_of(&home.app.config.settings, &player.serial).unwrap();
        home.app.config.settings.active_device = key.clone();
        home.forget(&player);
        assert!(home.app.screen == Screen::Devices, "{}", home.shown());
        assert!(
            home.app.toast.contains("approval withdrawn"),
            "{}",
            home.app.toast
        );
        assert_eq!(times(&player, "POST /api/v1/auth/logout"), 1);
        assert_eq!(home.token_of(&player), None);
        assert!(!sync_file(&home).contains(&player.serial));
        assert!(home.app.config.settings.devices.is_empty());
        assert!(home.app.config.settings.wifi_route().is_none());
        // it can be paired again
        home.pair(&player);
        assert!(home.token_of(&player).is_some());
    }

    #[test]
    fn a_walkman_known_by_cable_only_loses_its_wifi() {
        let player = StandIn::own(Fault::None);
        let mut home = Home::new();
        home.pair(&player);
        let settings = &mut home.app.config.settings;
        let key = saved::key_of(settings, &player.serial).unwrap();
        let profile = settings.devices.get_mut(&key).unwrap();
        profile.internal_serial = "aaaa0001".into();
        profile.selection.likes = true;
        home.app.ask_to_forget(&key);
        assert!(home.app.confirm.question.starts_with("Stop syncing"));
        home.forget(&player);
        let profile = &home.app.config.settings.devices[&key];
        assert!(profile.wifi_serial.is_empty() && profile.wifi_address.is_empty());
        assert!(profile.selection.likes);
        assert_eq!(home.token_of(&player), None);
    }

    /// The user has to know that its side of the approval goes on.
    #[test]
    fn a_walkman_that_is_away_is_forgotten_and_it_is_said() {
        for gone in [true, false] {
            let player = StandIn::own(Fault::None);
            let mut home = Home::new();
            home.pair(&player);
            match gone {
                // another one has its address now
                true => player.becomes("ffffff"),
                false => player.now(Fault::NoLogout),
            }
            home.forget(&player);
            let shown = home.shown();
            assert!(shown.contains("could not be told"), "{shown}");
            assert!(shown.contains("30 days"), "{shown}");
            assert_eq!(home.token_of(&player), None);
            assert!(home.app.config.settings.devices.is_empty());
        }
    }

    #[test]
    fn a_walkman_whose_token_cannot_be_removed_stays() {
        let player = StandIn::own(Fault::None);
        let mut home = Home::new();
        home.pair(&player);
        std::fs::write(home.files().credentials, "damaged").unwrap();
        home.forget(&player);
        assert!(
            home.app.toast.contains("is not forgotten"),
            "{}",
            home.app.toast
        );
        assert!(saved::key_of(&home.app.config.settings, &player.serial).is_some());
    }

    #[test]
    fn a_player_that_was_never_paired_is_not_forgotten() {
        let mut app = crate::tui::testing::devices_app();
        app.handle_devices(KeyCode::Char('f'));
        assert!(app.screen == Screen::Devices && app.toast.contains("never paired"));
    }
}
