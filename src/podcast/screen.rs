//! The Podcasts screen, behind dashboard key `7`: podcasts on the left, the
//! highlighted one's episodes on the right. Its drawing is in `draw.rs`.
//!
//! Like Choose music it edits a copy of the player's rules
//! ([`PodcastSelection`]) and plans them again on every change, so the boxes
//! and totals are what the rules mean now; `s` saves. Following, unfollowing
//! and marking played take effect at once.
//!
//! Feeds and searches run on their own threads and report through
//! [`PodcastScreen::poll`], so the screen stays usable meanwhile.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::art::Covers;
use super::rules::{self, Action, Decision, PodcastSelection, Rule, ShowRule, Why};
use super::search::{Directory, Found, Hit};
use super::store::{Podcast, Store};
use super::{http, opml, refresh, Episode};
use crate::catalog::Catalog;
use crate::sync::config::AppConfig;
use crate::util::clock;
use crate::util::format::{self, plural};

const MAX_COUNT: u32 = 50;

/// The rules offered, in the popups' order.
pub(super) const CHOICES: [(Rule, &str, &str); 4] = [
    (
        Rule::NewestUnplayed,
        "Newest unplayed",
        "news and talk: always the latest",
    ),
    (
        Rule::NextUnplayed,
        "Next unplayed",
        "stories: in order, from the oldest",
    ),
    (
        Rule::AllUnplayed,
        "All unplayed",
        "everything not played yet",
    ),
    (
        Rule::PickedOnly,
        "Only the ones I pick",
        "nothing goes on by itself",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Podcasts,
    Episodes,
}

/// A row of the left pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// New episodes of every podcast.
    New,
    /// By place in [`Store::podcasts`].
    Podcast(usize),
}

pub struct AddBox {
    pub input: String,
    pub hits: Vec<Hit>,
    pub cursor: usize,
    /// The keys go to the results, not the text.
    pub in_list: bool,
    /// Index into [`CHOICES`]; past the end is "not on this player".
    pub choice: usize,
    /// What it is waiting for; answers to anything else are dropped.
    pub waiting: Option<u64>,
    pub note: Result<String, String>,
}

pub struct RuleBox {
    pub show: String,
    /// Index into [`CHOICES`]; past the end is "not on this player".
    pub choice: usize,
    pub count: u32,
    /// What this podcast's episodes would do with it.
    pub outcome: Vec<Decision>,
}

pub enum Overlay {
    None,
    Help,
    Leave,
    Unfollow(String),
    Rule(RuleBox),
    Add(AddBox),
}

/// What the app should do after a key.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Stay,
    /// Save these rules for the player, then tell the screen with
    /// [`PodcastScreen::saved`].
    Save {
        rules: PodcastSelection,
        leave: bool,
    },
    Leave,
}

enum Msg {
    Checking(String, usize, usize),
    Checked(Vec<Podcast>),
    Found(u64, Result<Found, String>),
    Added {
        ticket: u64,
        keep: bool,
        rule: ShowRule,
        result: Result<Box<Podcast>, String>,
    },
}

/// The player the screen is for.
#[derive(Clone, Debug, Default)]
pub struct Player {
    pub name: String,
    pub serial: String,
    pub rules: PodcastSelection,
    /// Bytes for music and podcasts together; 0 = unknown.
    pub budget: u64,
    /// Bytes the music planned for it takes.
    pub music: u64,
    /// Podcast Index key and secret, when saved.
    pub podcast_index: Option<(String, String)>,
    /// Why a sync puts no podcasts on it; empty when it does.
    pub not_synced: &'static str,
}

impl Player {
    pub fn of(config: &AppConfig, budget: u64, music: u64) -> Self {
        let profile = config.settings.active_profile();
        Self {
            name: config.device_name(),
            serial: profile
                .map(|p| p.primary_serial().to_string())
                .unwrap_or_default(),
            rules: profile.map(|p| p.podcasts.clone()).unwrap_or_default(),
            budget,
            music,
            podcast_index: config.credentials.podcastindex(),
            not_synced: super::sync::unsupported(config),
        }
    }
}

pub struct PodcastScreen {
    pub player: Player,
    pub store: Store,
    store_path: PathBuf,
    catalog: Catalog,
    /// Every podcast's episodes, each podcast's together, newest first.
    pub episodes: Vec<Episode>,
    of_show: HashMap<String, Range<usize>>,
    pub on_player: HashSet<(String, String)>,
    /// The rules as edited; `player.rules` is as saved.
    pub rules: PodcastSelection,
    /// What the rules do with each of `episodes`; None = podcast has no rule.
    pub decided: Vec<Option<Decision>>,
    /// New since its podcast was last opened. Kept while that podcast is open.
    pub fresh: HashSet<(String, String)>,
    pub pane: Pane,
    pub row: usize,
    pub episode: usize,
    pub filters: [String; 2],
    pub filtering: bool,
    pub overlay: Overlay,
    /// The last thing that happened, until the next key.
    pub note: Result<String, String>,
    pub checking: Option<(String, usize, usize)>,
    jobs: Vec<Receiver<Msg>>,
    ticket: u64,
    directory: Arc<Mutex<Directory>>,
    /// Who hears the words searched for.
    pub searches: &'static str,
    pub covers: Covers,
    pub(super) offsets: [Cell<usize>; 2],
    pub(super) page: Cell<usize>,
}

impl PodcastScreen {
    pub fn open(player: Player) -> Result<Self, String> {
        Self::open_at(player, Store::path(), None, Some(Covers::default_dir()))
    }

    pub fn open_at(
        player: Player,
        store_path: PathBuf,
        catalog: Option<&std::path::Path>,
        covers: Option<PathBuf>,
    ) -> Result<Self, String> {
        let _span = crate::trace::span("podcasts.open");
        let store = Store::load_from(&store_path)?;
        let catalog = Catalog::open(catalog).map_err(|e| format!("catalog: {e}"))?;
        let covers = Covers::new(covers, store.podcasts.iter().map(|p| p.image.clone()));
        let directory = Directory::new(player.podcast_index.clone());
        let mut s = Self {
            covers,
            rules: player.rules.clone(),
            on_player: catalog
                .podcast_on_player(&player.serial)
                .into_iter()
                .map(|o| (o.show, o.episode))
                .collect(),
            player,
            store,
            store_path,
            catalog,
            episodes: Vec::new(),
            of_show: HashMap::new(),
            decided: Vec::new(),
            fresh: HashSet::new(),
            pane: Pane::Podcasts,
            row: 0,
            episode: 0,
            filters: Default::default(),
            filtering: false,
            overlay: Overlay::None,
            note: Ok(String::new()),
            checking: None,
            jobs: Vec::new(),
            ticket: 0,
            searches: directory.names(),
            directory: Arc::new(Mutex::new(directory)),
            offsets: Default::default(),
            page: Cell::new(10),
        };
        s.sort();
        s.reload();
        // start on the first podcast; "New episodes" when there are any
        s.row = usize::from(s.fresh.is_empty() && !s.store.podcasts.is_empty());
        Ok(s)
    }

    fn sort(&mut self) {
        self.store.podcasts.sort_by_cached_key(|p| {
            let title = p.title.to_lowercase();
            title
                .strip_prefix("the ")
                .map_or(title.clone(), str::to_string)
        });
    }

    /// Reads the episodes again, then what is new and what the rules do.
    fn reload(&mut self) {
        self.episodes.clear();
        self.of_show.clear();
        for p in &self.store.podcasts {
            let from = self.episodes.len();
            self.episodes.extend(self.catalog.podcast_episodes(&p.id));
            let mine = from..self.episodes.len();
            for e in &self.episodes[mine.clone()] {
                if e.first_seen > p.opened && e.in_feed && !e.played {
                    self.fresh.insert((e.show.clone(), e.id.clone()));
                }
            }
            self.of_show.insert(p.id.clone(), mine);
        }
        self.decide();
    }

    fn plan(&self, rules: &PodcastSelection) -> rules::Plan {
        let space = (self.player.budget > 0).then_some(self.player.budget);
        rules::plan(rules, &self.episodes, &self.on_player, space)
    }

    fn decide(&mut self) {
        // decisions come in the episodes' order, without those of podcasts
        // that have no rule
        let mut decisions = self.plan(&self.rules).decisions.into_iter().peekable();
        self.decided = self
            .episodes
            .iter()
            .map(|e| decisions.next_if(|d| d.show == e.show && d.episode == e.id))
            .collect();
    }

    fn edit(&mut self, change: impl FnOnce(&mut PodcastSelection)) {
        change(&mut self.rules);
        self.decide();
    }

    pub fn dirty(&self) -> bool {
        self.rules != self.player.rules
    }

    pub fn saved(&mut self, rules: PodcastSelection) {
        self.player.rules = rules;
        // adding a podcast saves too, and has more to say
        if self.note.as_ref().is_ok_and(String::is_empty) {
            self.note = Ok(format!("saved for {}", self.player.name));
        }
    }

    /// Feeds are still being checked.
    pub fn working(&self) -> bool {
        !self.jobs.is_empty()
    }

    // ---- what is shown

    pub fn rows(&self) -> Vec<Row> {
        let filter = self.filters[0].to_lowercase();
        let mut rows = Vec::new();
        if filter.is_empty() && !self.store.podcasts.is_empty() {
            rows.push(Row::New);
        }
        rows.extend(
            self.store
                .podcasts
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    filter.is_empty()
                        || p.title.to_lowercase().contains(&filter)
                        || p.author.to_lowercase().contains(&filter)
                })
                .map(|(i, _)| Row::Podcast(i)),
        );
        rows
    }

    pub fn current_row(&self) -> Option<Row> {
        let rows = self.rows();
        rows.get(self.row.min(rows.len().saturating_sub(1)))
            .copied()
    }

    /// The highlighted podcast; None on "New episodes".
    pub fn podcast(&self) -> Option<&Podcast> {
        match self.current_row()? {
            Row::New => None,
            Row::Podcast(i) => self.store.podcasts.get(i),
        }
    }

    pub fn show_range(&self, show: &str) -> Range<usize> {
        self.of_show.get(show).cloned().unwrap_or(0..0)
    }

    pub fn is_fresh(&self, e: &Episode) -> bool {
        !e.played && self.fresh.contains(&(e.show.clone(), e.id.clone()))
    }

    /// The right pane's episodes, as places in `episodes`.
    pub fn listed(&self) -> Vec<usize> {
        let filter = self.filters[1].to_lowercase();
        let hit = |i: &usize| {
            filter.is_empty() || self.episodes[*i].title.to_lowercase().contains(&filter)
        };
        match self.current_row() {
            None => Vec::new(),
            Some(Row::Podcast(p)) => self
                .show_range(&self.store.podcasts[p].id)
                .filter(hit)
                .collect(),
            Some(Row::New) => {
                let mut all: Vec<usize> = (0..self.episodes.len())
                    .filter(|&i| self.is_fresh(&self.episodes[i]))
                    .filter(hit)
                    .collect();
                all.sort_by_key(|&i| std::cmp::Reverse(self.episodes[i].published));
                all
            }
        }
    }

    pub fn current_episode(&self) -> Option<usize> {
        let listed = self.listed();
        listed
            .get(self.episode.min(listed.len().saturating_sub(1)))
            .copied()
    }

    pub fn title_of(&self, show: &str) -> &str {
        self.store.get(show).map_or("", |p| p.title.as_str())
    }

    /// Its rule on this player, unless it is off.
    pub fn rule_of(&self, show: &str) -> Option<&ShowRule> {
        self.rules.shows.get(show).filter(|r| !r.off)
    }

    // ---- keys

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Outcome::Stay;
        }
        self.note = Ok(String::new());
        match std::mem::replace(&mut self.overlay, Overlay::None) {
            Overlay::None => {}
            Overlay::Help => {
                if !matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?' | 'q')
                ) {
                    self.overlay = Overlay::Help;
                }
                return Outcome::Stay;
            }
            Overlay::Leave => {
                match key.code {
                    KeyCode::Char('s') => return self.save(true),
                    KeyCode::Char('y') => return Outcome::Leave,
                    KeyCode::Char('n') | KeyCode::Esc => {}
                    _ => self.overlay = Overlay::Leave,
                }
                return Outcome::Stay;
            }
            Overlay::Unfollow(id) => {
                match key.code {
                    KeyCode::Char('y') => self.unfollow(&id),
                    KeyCode::Char('t') if self.has_on_player(&id) => {
                        self.unfollow(&id);
                        self.rules.shows.entry(id).or_default().off = true;
                        self.note = Ok(format!(
                            "its episodes come off {} at the next sync, once you save (s)",
                            self.player.name
                        ));
                    }
                    KeyCode::Char('n') | KeyCode::Esc => {}
                    _ => self.overlay = Overlay::Unfollow(id),
                }
                return Outcome::Stay;
            }
            Overlay::Rule(b) => {
                self.rule_key(b, key.code);
                return Outcome::Stay;
            }
            Overlay::Add(b) => return self.add_key(b, key.code),
        }
        if self.filtering {
            self.filter_key(key.code);
            return Outcome::Stay;
        }
        let page = self.page.get().max(1) as isize;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Home => self.move_by(isize::MIN / 2),
            KeyCode::End => self.move_by(isize::MAX / 2),
            KeyCode::Tab | KeyCode::BackTab => match self.pane {
                Pane::Podcasts => self.enter_episodes(),
                Pane::Episodes => self.leave_episodes(),
            },
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.enter_episodes(),
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => self.leave_episodes(),
            KeyCode::Char(' ') if self.pane == Pane::Podcasts => self.toggle_podcast(),
            KeyCode::Char(' ') => self.toggle_episode(),
            KeyCode::Char('x') if self.pane == Pane::Episodes => self.leave_out(),
            KeyCode::Char('m') if self.pane == Pane::Episodes => self.mark_played(),
            KeyCode::Char('n') => self.open_rule(),
            KeyCode::Char('/') => {
                self.filtering = true;
            }
            KeyCode::Char('+' | 'a') => self.open_add(""),
            KeyCode::Char('o') => {
                self.open_add("Type the path of an OPML file another podcast app exported.")
            }
            KeyCode::Char('u') => self.check(Vec::new()),
            KeyCode::Char('r') => {
                if let Some(id) = self.podcast().map(|p| p.id.clone()) {
                    self.check(vec![id]);
                }
            }
            KeyCode::Delete | KeyCode::Char('d') if self.pane == Pane::Podcasts => {
                if let Some(p) = self.podcast() {
                    self.overlay = Overlay::Unfollow(p.id.clone());
                }
            }
            KeyCode::Char('?') => self.overlay = Overlay::Help,
            KeyCode::Char('s') => return self.save(false),
            KeyCode::Esc if !self.filters[self.pane as usize].is_empty() => {
                self.filters[self.pane as usize].clear();
                self.reset_cursor();
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                if !self.dirty() {
                    return Outcome::Leave;
                }
                self.overlay = Overlay::Leave;
            }
            _ => {}
        }
        Outcome::Stay
    }

    fn save(&self, leave: bool) -> Outcome {
        Outcome::Save {
            rules: self.rules.clone(),
            leave,
        }
    }

    fn filter_key(&mut self, code: KeyCode) {
        let filter = &mut self.filters[self.pane as usize];
        match code {
            KeyCode::Enter | KeyCode::Down | KeyCode::Tab => {
                self.filtering = false;
                return;
            }
            KeyCode::Esc => {
                filter.clear();
                self.filtering = false;
            }
            KeyCode::Backspace => {
                filter.pop();
            }
            KeyCode::Char(c) => filter.push(c),
            _ => return,
        }
        self.reset_cursor();
    }

    fn reset_cursor(&mut self) {
        match self.pane {
            Pane::Podcasts => {
                self.row = 0;
                self.episode = 0;
            }
            Pane::Episodes => self.episode = 0,
        }
    }

    fn move_by(&mut self, by: isize) {
        let (at, len) = match self.pane {
            Pane::Podcasts => (self.row, self.rows().len()),
            Pane::Episodes => (self.episode, self.listed().len()),
        };
        let to = (at.min(len.saturating_sub(1)) as isize)
            .saturating_add(by)
            .clamp(0, len.saturating_sub(1) as isize) as usize;
        match self.pane {
            Pane::Podcasts if to != self.row => {
                self.row = to;
                self.episode = 0;
                self.filters[1].clear();
            }
            Pane::Podcasts => {}
            Pane::Episodes => self.episode = to,
        }
    }

    fn enter_episodes(&mut self) {
        if self.current_row().is_none() || self.pane == Pane::Episodes {
            return;
        }
        self.pane = Pane::Episodes;
        // opened: later episodes are new next time, these stay marked while
        // it is open
        if let Some(id) = self.podcast().map(|p| p.id.clone()) {
            if let Some(p) = self.store.get_mut(&id) {
                p.opened = clock::secs();
            }
            self.save_store();
        }
    }

    fn leave_episodes(&mut self) {
        if self.pane == Pane::Podcasts {
            return;
        }
        self.pane = Pane::Podcasts;
        self.filters[1].clear();
        self.episode = 0;
        if let Some(id) = self.podcast().map(|p| p.id.clone()) {
            self.fresh.retain(|(show, _)| *show != id);
        }
    }

    fn save_store(&mut self) {
        if let Err(e) = self.store.save_to(&self.store_path) {
            self.note = Err(format!("could not save your podcasts: {e}"));
        }
    }

    // ---- rules

    fn toggle_podcast(&mut self) {
        let Some(id) = self.podcast().map(|p| p.id.clone()) else {
            return;
        };
        self.edit(|r| match r.shows.get_mut(&id) {
            Some(rule) => rule.off = !rule.off,
            None => {
                r.shows.insert(id, ShowRule::default());
            }
        });
    }

    /// Whether episode `i` is meant to go on (or stay on), room or not.
    fn is_chosen(&self, i: usize) -> bool {
        self.decided[i]
            .as_ref()
            .is_some_and(|d| matches!(d.action, Action::Add | Action::Keep) || d.why == Why::NoRoom)
    }

    /// The podcast's rule to change for one episode. A podcast that is not on
    /// this player gets "only the ones I pick"; one turned off says so.
    fn rule_for_episode(&mut self, i: usize) -> bool {
        let show = self.episodes[i].show.clone();
        if self.rules.shows.get(&show).is_some_and(|r| r.off) {
            self.note = Err(format!(
                "{} is off for this player: turn it on first (space on it, or n)",
                self.title_of(&show)
            ));
            return false;
        }
        self.rules.shows.entry(show).or_insert_with(|| ShowRule {
            rule: Rule::PickedOnly,
            ..Default::default()
        });
        true
    }

    fn change_episode(&mut self, i: usize, change: impl FnOnce(&mut ShowRule, &str)) {
        let (show, id) = (self.episodes[i].show.clone(), self.episodes[i].id.clone());
        self.edit(|r| {
            if let Some(rule) = r.shows.get_mut(&show) {
                change(rule, &id);
            }
        });
    }

    /// `space`: goes on, or not. Undoes a choice made by hand when that is
    /// enough, else makes one.
    fn toggle_episode(&mut self) {
        let Some(i) = self.current_episode() else {
            return;
        };
        if !self.rule_for_episode(i) {
            return;
        }
        self.decide();
        if self.is_chosen(i) {
            self.change_episode(i, |r, id| {
                r.pick.remove(id);
            });
            if self.is_chosen(i) {
                self.change_episode(i, |r, id| {
                    r.skip.insert(id.into());
                });
            }
        } else {
            self.change_episode(i, |r, id| {
                r.skip.remove(id);
            });
            if !self.is_chosen(i) {
                self.change_episode(i, |r, id| {
                    r.pick.insert(id.into());
                });
            }
        }
    }

    fn leave_out(&mut self) {
        let Some(i) = self.current_episode() else {
            return;
        };
        if self.rule_for_episode(i) {
            self.change_episode(i, |r, id| r.toggle_skip(id));
        }
    }

    fn mark_played(&mut self) {
        let Some(i) = self.current_episode() else {
            return;
        };
        let e = &self.episodes[i];
        let played = !e.played;
        if let Err(err) = self.catalog.mark_podcast_played(&e.show, &e.id, played) {
            self.note = Err(format!("could not mark it: {err}"));
            return;
        }
        let e = &mut self.episodes[i];
        e.played = played;
        e.position_ms = 0;
        self.note = Ok(format!(
            "marked {}: {}",
            if played { "played" } else { "unplayed" },
            e.title
        ));
        self.decide();
        let last = self.listed().len().saturating_sub(1);
        self.episode = self.episode.min(last);
    }

    fn open_rule(&mut self) {
        // on "New episodes", the highlighted episode's podcast
        let show = match (self.podcast(), self.pane) {
            (Some(p), _) => p.id.clone(),
            (None, Pane::Episodes) => match self.current_episode() {
                Some(i) => self.episodes[i].show.clone(),
                None => return,
            },
            _ => return,
        };
        let rule = self.rules.shows.get(&show);
        let choice = match rule {
            Some(r) if !r.off => CHOICES.iter().position(|c| c.0 == r.rule).unwrap_or(0),
            _ => CHOICES.len(),
        };
        let mut b = RuleBox {
            choice,
            count: rule.map_or(ShowRule::default().count, |r| r.count),
            show,
            outcome: Vec::new(),
        };
        self.try_rule(&mut b);
        self.overlay = Overlay::Rule(b);
    }

    /// The rules with the popup's choice in them.
    fn with_choice(&self, b: &RuleBox) -> PodcastSelection {
        let mut rules = self.rules.clone();
        if b.choice < CHOICES.len() {
            let r = rules.shows.entry(b.show.clone()).or_default();
            r.rule = CHOICES[b.choice].0;
            r.count = b.count;
            r.off = false;
        } else if let Some(r) = rules.shows.get_mut(&b.show) {
            r.off = true;
        }
        rules
    }

    fn try_rule(&self, b: &mut RuleBox) {
        b.outcome = self
            .plan(&self.with_choice(b))
            .decisions
            .into_iter()
            .filter(|d| d.show == b.show && (d.action != Action::Leave || d.why == Why::NoRoom))
            .collect();
    }

    fn rule_key(&mut self, mut b: RuleBox, code: KeyCode) {
        match code {
            KeyCode::Esc | KeyCode::Char('q') => return,
            KeyCode::Enter | KeyCode::Char(' ') => {
                let rules = self.with_choice(&b);
                self.edit(|r| *r = rules);
                return;
            }
            KeyCode::Up | KeyCode::Char('k') => b.choice = b.choice.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j' | 'n') => {
                b.choice = (b.choice + 1).min(CHOICES.len())
            }
            KeyCode::Left | KeyCode::Char('h' | '-') => b.count = b.count.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l' | '+') => b.count = (b.count + 1).min(MAX_COUNT),
            _ => {}
        }
        b.count = b.count.clamp(1, MAX_COUNT);
        self.try_rule(&mut b);
        self.overlay = Overlay::Rule(b);
    }

    // ---- following

    fn open_add(&mut self, note: &str) {
        self.overlay = Overlay::Add(AddBox {
            input: String::new(),
            hits: Vec::new(),
            cursor: 0,
            in_list: false,
            choice: 0,
            waiting: None,
            note: Ok(note.into()),
        });
    }

    fn add_key(&mut self, mut b: AddBox, code: KeyCode) -> Outcome {
        match code {
            // an answer still on its way is dropped
            KeyCode::Esc => return Outcome::Stay,
            KeyCode::Tab | KeyCode::BackTab => b.in_list = !b.in_list && !b.hits.is_empty(),
            KeyCode::Down if !b.in_list => b.in_list = !b.hits.is_empty(),
            KeyCode::Left if b.in_list => b.choice = b.choice.saturating_sub(1),
            KeyCode::Right if b.in_list => b.choice = (b.choice + 1).min(CHOICES.len()),
            KeyCode::Up if b.in_list && b.cursor == 0 => b.in_list = false,
            KeyCode::Up | KeyCode::Char('k') if b.in_list => b.cursor = b.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') if b.in_list => {
                b.cursor = (b.cursor + 1).min(b.hits.len().saturating_sub(1))
            }
            KeyCode::Enter | KeyCode::Char('+') if b.in_list && b.waiting.is_none() => {
                if let Some(hit) = b.hits.get(b.cursor).cloned() {
                    let keep = code != KeyCode::Enter;
                    return self.add(b, &hit.feed_url, &hit.title, keep);
                }
            }
            KeyCode::Enter if !b.in_list && b.waiting.is_none() => return self.submit(b),
            KeyCode::Backspace if !b.in_list => {
                b.input.pop();
            }
            KeyCode::Char(c) if !b.in_list => b.input.push(c),
            _ => {}
        }
        self.overlay = Overlay::Add(b);
        Outcome::Stay
    }

    /// ⏎ in the text: an OPML file, an address, or words to search for.
    fn submit(&mut self, mut b: AddBox) -> Outcome {
        let text = b.input.trim().to_string();
        // a file dragged onto a terminal arrives quoted or with \ before spaces
        let path = text.trim_matches(['\'', '"']).replace("\\ ", " ");
        let path = match (path.strip_prefix("~/"), dirs::home_dir()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(path),
        };
        if text.is_empty() {
            self.overlay = Overlay::Add(b);
            return Outcome::Stay;
        }
        if path.is_file() {
            match std::fs::read(&path)
                .map_err(|e| format!("could not read it: {e}"))
                .and_then(|bytes| opml::parse(&bytes))
            {
                Ok(list) => self.import(list),
                Err(e) => {
                    b.note = Err(e);
                    self.overlay = Overlay::Add(b);
                }
            }
            return Outcome::Stay;
        }
        let lower = text.to_lowercase();
        if lower.ends_with(".opml") && !lower.contains("://") {
            b.note = Err("there is no such file".into());
            self.overlay = Overlay::Add(b);
            return Outcome::Stay;
        }
        let address = !text.contains(char::is_whitespace)
            && (text.contains("://") || (text.contains('.') && text.contains('/')))
            || lower.starts_with("feed:");
        if address {
            return match http::clean_url(&text) {
                Ok(url) => self.add(b, &url, "", false),
                Err(e) => {
                    b.note = Err(e);
                    self.overlay = Overlay::Add(b);
                    Outcome::Stay
                }
            };
        }
        let ticket = self.next_ticket();
        b.waiting = Some(ticket);
        b.note = Ok(format!("Searching {}…", self.searches));
        self.overlay = Overlay::Add(b);
        let directory = Arc::clone(&self.directory);
        self.job(move |send| {
            let hits = match directory.lock() {
                Ok(mut d) => d.search(&text),
                Err(_) => Err("the search stopped working: leave this screen and come back".into()),
            };
            send(Msg::Found(ticket, hits));
        });
        Outcome::Stay
    }

    /// Reads the feed first, so a wrong address is never followed.
    fn add(&mut self, mut b: AddBox, url: &str, title: &str, keep: bool) -> Outcome {
        let rule = ShowRule {
            rule: CHOICES.get(b.choice).map_or(Rule::NewestUnplayed, |c| c.0),
            off: b.choice >= CHOICES.len(),
            ..Default::default()
        };
        let mut trial = self.store.clone();
        let id = match trial.follow(url, title) {
            Ok((id, true)) => id,
            Ok((id, false)) => {
                b.note = Ok(format!("you follow {} already", self.title_of(&id)));
                if !keep {
                    self.select(&id);
                    self.note = b.note;
                    return Outcome::Stay;
                }
                self.overlay = Overlay::Add(b);
                return Outcome::Stay;
            }
            Err(e) => {
                b.note = Err(e);
                self.overlay = Overlay::Add(b);
                return Outcome::Stay;
            }
        };
        let ticket = self.next_ticket();
        b.waiting = Some(ticket);
        b.note = Ok("Reading the feed…".into());
        self.overlay = Overlay::Add(b);
        let catalog = self.catalog.path.clone();
        self.job(move |send| {
            let result = Catalog::open(Some(&catalog))
                .map_err(|e| format!("catalog: {e}"))
                .and_then(|mut cat| {
                    let ids = [id.clone()];
                    refresh::refresh(&mut trial, &mut cat, &ids, &mut |_, _, _| {})
                        .pop()
                        .map_or(Err("nothing to read".into()), |c| c.result)
                })
                .and_then(|_| trial.unfollow(&id).ok_or("nothing to read".into()))
                .map(Box::new);
            send(Msg::Added {
                ticket,
                keep,
                rule,
                result,
            });
        });
        Outcome::Stay
    }

    fn import(&mut self, list: Vec<opml::Outline>) {
        let mut added = Vec::new();
        let mut known = 0;
        for o in list {
            match self.store.follow(&o.url, &o.title) {
                Ok((id, true)) => added.push(id),
                Ok(_) => known += 1,
                Err(_) => {}
            }
        }
        self.sort();
        self.reload();
        if let Some(first) = added.first().cloned() {
            self.select(&first);
        }
        let mut note = format!("now following {} more", added.len());
        if known > 0 {
            note.push_str(&format!(", {known} followed already"));
        }
        if !added.is_empty() {
            // a long list must not fill the player by itself
            note.push_str(": space puts a podcast on this player");
        }
        self.note = Ok(note);
        self.save_store();
        if !added.is_empty() {
            self.check(added);
        }
    }

    pub(super) fn has_on_player(&self, show: &str) -> bool {
        self.on_player.iter().any(|(s, _)| s == show)
    }

    fn unfollow(&mut self, id: &str) {
        let Some(p) = self.store.unfollow(id) else {
            return;
        };
        // its rules and played episodes are kept, for following it again
        self.fresh.retain(|(show, _)| show != id);
        self.reload();
        self.row = self.row.min(self.rows().len().saturating_sub(1));
        self.episode = 0;
        self.note = Ok(format!("no longer following {}", p.title));
        self.drop_unused_cover(&p.image);
        self.save_store();
    }

    fn drop_unused_cover(&self, url: &str) {
        if !self.store.podcasts.iter().any(|p| p.image == url) {
            self.covers.drop_saved(url);
        }
    }

    fn select(&mut self, id: &str) {
        self.filters = Default::default();
        self.pane = Pane::Podcasts;
        self.episode = 0;
        let store = &self.store;
        if let Some(at) = self
            .rows()
            .iter()
            .position(|r| matches!(r, Row::Podcast(i) if store.podcasts[*i].id == id))
        {
            self.row = at;
        }
    }

    // ---- work in the background

    fn next_ticket(&mut self) -> u64 {
        self.ticket += 1;
        self.ticket
    }

    fn job(&mut self, work: impl FnOnce(&dyn Fn(Msg)) + Send + 'static) {
        let (tx, rx) = channel();
        self.jobs.push(rx);
        std::thread::spawn(move || {
            work(&|msg| {
                let _ = tx.send(msg);
            })
        });
    }

    /// Checks these feeds, or every one.
    fn check(&mut self, ids: Vec<String>) {
        if self.store.podcasts.is_empty() {
            return;
        }
        if self.checking.is_some() {
            self.note = Ok("still checking feeds".into());
            return;
        }
        self.covers.retry();
        self.checking = Some((String::new(), 0, 0));
        let mut store = self.store.clone();
        let catalog = self.catalog.path.clone();
        self.job(move |send| {
            if let Ok(mut cat) = Catalog::open(Some(&catalog)) {
                refresh::refresh(&mut store, &mut cat, &ids, &mut |title, n, of| {
                    send(Msg::Checking(title.into(), n, of))
                });
            }
            store
                .podcasts
                .retain(|p| ids.is_empty() || ids.contains(&p.id));
            send(Msg::Checked(store.podcasts));
        });
    }

    /// Takes in what the background work has done. A podcast just added can
    /// need its rule saved: the outcome is for the app, as from [`Self::key`].
    pub fn poll(&mut self) -> Outcome {
        self.covers.poll();
        let mut messages = Vec::new();
        self.jobs.retain(|rx| loop {
            match rx.try_recv() {
                Ok(msg) => messages.push(msg),
                Err(TryRecvError::Empty) => break true,
                Err(TryRecvError::Disconnected) => break false,
            }
        });
        let mut outcome = Outcome::Stay;
        for msg in messages {
            match msg {
                Msg::Checking(title, n, of) => self.checking = Some((title, n, of)),
                Msg::Checked(podcasts) => self.checked(podcasts),
                Msg::Found(ticket, result) => {
                    if let Overlay::Add(b) = &mut self.overlay {
                        if b.waiting == Some(ticket) {
                            b.waiting = None;
                            b.cursor = 0;
                            b.note = result.map(|Found { hits, trouble }| {
                                b.in_list = !hits.is_empty();
                                b.hits = hits;
                                match b.hits.len() {
                                    _ if !trouble.is_empty() => trouble,
                                    0 => "Nothing found. Try fewer words, or the feed's address."
                                        .into(),
                                    _ => String::new(),
                                }
                            });
                        }
                    }
                }
                Msg::Added {
                    ticket,
                    keep,
                    rule,
                    result,
                } => {
                    if let Some(rules) = self.added(ticket, keep, rule, result) {
                        outcome = Outcome::Save {
                            rules,
                            leave: false,
                        };
                    }
                }
            }
        }
        // a job that died without a word must not look busy for ever
        if self.jobs.is_empty() {
            self.checking = None;
            if let Overlay::Add(b) = &mut self.overlay {
                if b.waiting.take().is_some() {
                    b.note = Err("that stopped unexpectedly: try again".into());
                }
            }
        }
        outcome
    }

    fn checked(&mut self, podcasts: Vec<Podcast>) {
        self.checking = None;
        let selected = self.podcast().map(|p| p.id.clone());
        let episode = self.current_episode().map(|i| self.episodes[i].id.clone());
        let before = self.fresh.len();
        let mut failed = Vec::new();
        let mut old_covers = Vec::new();
        for p in podcasts {
            // unfollowed meanwhile: nothing to update
            let Some(mine) = self.store.get_mut(&p.id) else {
                continue;
            };
            if !p.error.is_empty() {
                failed.push(p.title.clone());
            }
            // a back catalogue read for the first time is not news
            let first = mine.checked == 0 && p.checked != 0;
            let opened = if first { clock::secs() } else { mine.opened };
            if mine.image != p.image {
                old_covers.push(mine.image.clone());
            }
            *mine = Podcast { opened, ..p };
        }
        for url in old_covers {
            self.drop_unused_cover(&url);
        }
        self.sort();
        self.reload();
        // keep the place: titles can change the order
        let pane = self.pane;
        if let Some(id) = selected {
            let filters = self.filters.clone();
            self.select(&id);
            if filters.iter().any(|f| !f.is_empty()) {
                self.filters = filters;
                self.row = 0;
            }
            self.pane = pane;
        }
        if let Some(id) = episode {
            let at = self
                .listed()
                .iter()
                .position(|&i| self.episodes[i].id == id);
            self.episode = at.unwrap_or(0);
        }
        let new = self.fresh.len().saturating_sub(before);
        self.note = match failed.as_slice() {
            [] => Ok(match new {
                0 => "feeds checked: nothing new".into(),
                1 => "feeds checked: 1 new episode".into(),
                n => format!("feeds checked: {n} new episodes"),
            }),
            [one] => Err(format!("could not check {one}; its episodes are kept")),
            more => Err(format!(
                "could not check {} podcasts; their episodes are kept",
                more.len()
            )),
        };
        self.save_store();
    }

    /// Follows a podcast whose feed was read. Returns the rules to save: those
    /// saved before plus this podcast's, without other unsaved changes.
    fn added(
        &mut self,
        ticket: u64,
        keep: bool,
        rule: ShowRule,
        result: Result<Box<Podcast>, String>,
    ) -> Option<PodcastSelection> {
        let Overlay::Add(b) = &mut self.overlay else {
            return None;
        };
        if b.waiting != Some(ticket) {
            return None;
        }
        b.waiting = None;
        let p = match result {
            Ok(p) => p,
            Err(e) => {
                b.note = Err(format!("not added: {e}"));
                return None;
            }
        };
        let (id, title) = (p.id.clone(), p.title.clone());
        self.store.podcasts.push(Podcast {
            opened: clock::secs(),
            ..*p
        });
        self.sort();
        // one followed before keeps the rule it had, unless it was off
        let old = self.rules.shows.get(&id).filter(|r| !r.off).cloned();
        let rule = old.unwrap_or(rule);
        let mut saved = self.player.rules.clone();
        for rules in [&mut saved, &mut self.rules] {
            rules.shows.insert(id.clone(), rule.clone());
        }
        self.reload();
        let (n, bytes, secs) = self.goes_on(&id);
        let note = if n == 0 {
            format!("following {title}: nothing goes on by itself")
        } else {
            format!(
                "following {title}: {} · {} · {}",
                plural(n, "episode"),
                super::draw::hours(secs),
                format::human_size(bytes)
            )
        };
        if keep {
            if let Overlay::Add(b) = &mut self.overlay {
                b.note = Ok(note);
            }
        } else {
            self.overlay = Overlay::None;
            self.select(&id);
            self.note = Ok(note);
        }
        self.save_store();
        Some(saved)
    }

    // ---- totals

    /// Episodes of a podcast on the player after a sync: how many, bytes and
    /// seconds.
    pub fn goes_on(&self, show: &str) -> (usize, u64, u64) {
        self.show_range(show)
            .filter_map(|i| self.decided[i].as_ref())
            .filter(|d| matches!(d.action, Action::Add | Action::Keep))
            .fold((0, 0, 0), |(n, b, s), d| {
                (n + 1, b + d.bytes, s + u64::from(d.length_s))
            })
    }

    /// Bytes to copy and to remove, for a podcast or all of them.
    pub fn changes(&self, show: Option<&str>) -> (u64, u64) {
        self.decided
            .iter()
            .flatten()
            .filter(|d| show.is_none_or(|s| d.show == s))
            .fold((0, 0), |(add, rm), d| match d.action {
                Action::Add => (add + d.bytes, rm),
                Action::Remove => (add, rm + d.bytes),
                _ => (add, rm),
            })
    }

    pub fn new_in(&self, show: &str) -> usize {
        self.show_range(show)
            .filter(|&i| self.is_fresh(&self.episodes[i]))
            .count()
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
