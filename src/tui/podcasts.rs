//! Opens the Podcasts screen (`crate::podcast::screen`) and says on the others
//! what is planned for this player's podcasts.

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::Frame;

use super::pictures::{CELL_ASPECT, COVERS, IMAGE_PROTOCOL};
use super::preview::{PreviewGroup, PreviewRow, PREVIEW_ROWS};
use super::scanned::{podcast_note, podcast_player};
use super::task::TaskResult;
use super::{draw_status, App, Screen};
use crate::secrets;
use crate::ui::theme::{fg, AMBER, GREEN, RED, YELLOW};
use crate::util::format::{self, plural};

impl App {
    /// Bytes of music on the player when last scanned.
    pub(super) fn open_podcasts(&mut self) {
        // its searches use the Podcast Index key, which may be in a store that
        // has not been opened yet; without it they use Apple's directory only
        let creds = &self.config.credentials;
        let fields = ["podcastindex_key", "podcastindex_secret"];
        if fields.iter().all(|f| creds.has(f))
            && creds.podcastindex().is_none()
            && secrets::state(&creds.place).is_none()
        {
            let creds = creds.clone();
            self.spawn("Opening podcasts", move |_| {
                TaskResult::PodcastsReady(creds.secret(fields[0]).err())
            });
            return;
        }
        let player = podcast_player(&self.config, self.report.as_ref());
        match crate::podcast::screen::PodcastScreen::open(player) {
            Ok(screen) => {
                self.toast.clear();
                self.podcasts = Some(Box::new(screen));
                self.screen = Screen::Podcasts;
            }
            Err(e) => self.toast = format!("could not open your podcasts: {e}"),
        }
    }

    pub(super) fn handle_podcasts(&mut self, key: KeyEvent) {
        match self.podcasts.as_mut() {
            Some(screen) => {
                let outcome = screen.key(key);
                self.podcast_outcome(outcome);
            }
            None => self.screen = Screen::Dashboard,
        }
    }

    /// What the Podcasts screen's feed checks and searches have done.
    pub(super) fn poll_podcasts(&mut self) {
        if let Some(screen) = self.podcasts.as_mut() {
            let outcome = screen.poll();
            self.podcast_outcome(outcome);
        }
    }

    fn podcast_outcome(&mut self, outcome: crate::podcast::screen::Outcome) {
        use crate::podcast::screen::Outcome;
        let leave = match outcome {
            Outcome::Stay => false,
            Outcome::Leave => true,
            Outcome::Save { rules, leave } => {
                self.config.settings.active_profile_mut().podcasts = rules.clone();
                let saved = self.config.persist();
                if let Some(screen) = self.podcasts.as_mut() {
                    match &saved {
                        Ok(_) => screen.saved(rules),
                        Err(e) => screen.note = Err(format!("could not save sync.json: {e}")),
                    }
                }
                leave && saved.is_ok()
            }
        };
        if leave {
            self.podcasts = None;
            self.screen = Screen::Dashboard;
            self.refresh_podcast_note();
            self.rebuild_preview();
        }
    }

    /// Reads this player's podcasts again for the dashboard and the Preview.
    pub(super) fn refresh_podcast_note(&mut self) {
        self.podcast_note = podcast_note(&self.config, self.report.as_ref());
    }
}

/// This player's podcasts in numbers, read when the plan or the choice
/// changes, not on every frame.
pub(super) struct PodcastNote {
    pub(super) followed: usize,
    /// Followed podcasts with a rule for this player.
    pub(super) on: usize,
    /// Episodes new since their podcast was last opened.
    pub(super) fresh: usize,
    /// Episodes chosen: on the player after a sync.
    pub(super) chosen: usize,
    pub(super) add: Vec<PreviewRow>,
    pub(super) remove: Vec<PreviewRow>,
    pub(super) add_bytes: u64,
    /// Whether a sync puts podcasts on this player.
    pub(super) synced: bool,
}

impl PodcastNote {
    pub(super) fn of(s: &crate::podcast::screen::PodcastScreen) -> Self {
        use crate::podcast::rules::Action;
        let mut note = Self {
            followed: s.store.podcasts.len(),
            on: s
                .store
                .podcasts
                .iter()
                .filter(|p| s.rule_of(&p.id).is_some())
                .count(),
            fresh: s.episodes.iter().filter(|e| s.is_fresh(e)).count(),
            chosen: 0,
            add: Vec::new(),
            remove: Vec::new(),
            add_bytes: s.changes(None).0,
            synced: s.player.not_synced.is_empty(),
        };
        for (e, d) in s.episodes.iter().zip(&s.decided) {
            let Some(d) = d else { continue };
            if matches!(d.action, Action::Add | Action::Keep) {
                note.chosen += 1;
            }
            let (sign, rows) = match d.action {
                Action::Add => ("+", &mut note.add),
                Action::Remove => ("−", &mut note.remove),
                _ => continue,
            };
            rows.push(PreviewRow {
                sign,
                name: format!("{} · {}", e.title, s.title_of(&e.show)),
                count: format::human_size(d.bytes),
                why: d.why.text().into(),
            });
        }
        note
    }

    pub(super) fn line(&self) -> Line<'static> {
        let mut spans = vec![Span::raw("Podcasts  ")];
        if self.synced {
            spans.extend([
                Span::styled(format!("+{}", self.add.len()), fg(GREEN)),
                Span::raw(" add   "),
                Span::styled(format!("−{}", self.remove.len()), fg(RED)),
                Span::raw(" remove"),
            ]);
        } else {
            spans.push(Span::raw(plural(self.chosen, "episode") + " chosen"));
            spans.push(Span::styled(" · not synced yet", fg(YELLOW)));
        }
        if self.fresh > 0 {
            spans.push(Span::styled(format!(" · {} new", self.fresh), fg(GREEN)));
        }
        Line::from(spans)
    }

    /// The Preview's group; podcasts are not in its album or file counts.
    pub(super) fn group(&self) -> Option<PreviewGroup> {
        if self.add.is_empty() && self.remove.is_empty() {
            return None;
        }
        // as many of each as fit, so a long list going on can't hide the
        // episodes coming off
        let half = PREVIEW_ROWS / 2;
        let removed = self
            .remove
            .len()
            .min(half.max(PREVIEW_ROWS.saturating_sub(self.add.len())));
        let added = self.add.len().min(PREVIEW_ROWS - removed);
        let mut rows = self.add[..added].to_vec();
        rows.extend_from_slice(&self.remove[..removed]);
        let more = self.add.len() + self.remove.len() - rows.len();
        if more > 0 {
            rows.push(PreviewRow {
                sign: "…",
                name: plural(more, "more episode"),
                count: String::new(),
                why: String::new(),
            });
        }
        Some(PreviewGroup {
            title: format!(
                "Podcasts{}  +{} · −{} · {}",
                if self.synced { "" } else { " (not synced yet)" },
                self.add.len(),
                self.remove.len(),
                format::human_size(self.add_bytes)
            ),
            color: AMBER,
            rows,
        })
    }
}

pub(super) fn draw_podcasts(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(screen) = &app.podcasts {
        let mut covers =
            crate::podcast::draw::CoverSpots::new(IMAGE_PROTOCOL.get().map(|_| CELL_ASPECT.get()));
        crate::podcast::draw::draw(frame, area, screen, &mut covers);
        COVERS.set(covers.placed);
        // a popup can reach the first row of a low terminal
        let popup = !matches!(screen.overlay, crate::podcast::screen::Overlay::None);
        if !popup || area.height >= 32 {
            draw_status(frame, area, app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::testing::render;

    #[test]
    fn dashboard_and_preview_name_the_podcasts() {
        let row = |sign, i: usize| PreviewRow {
            sign,
            name: format!("Episode {i} · The Tide"),
            count: "1.0 MB".into(),
            why: "rule".into(),
        };
        let mut note = PodcastNote {
            followed: 2,
            on: 1,
            fresh: 3,
            chosen: 12,
            add: (0..12).map(|i| row("+", i)).collect(),
            remove: vec![row("−", 90), row("−", 91)],
            add_bytes: 12 << 20,
            synced: false,
        };
        let group = note.group().unwrap();
        assert_eq!(group.rows.len(), PREVIEW_ROWS + 1);
        assert_eq!(group.rows.iter().filter(|r| r.sign == "−").count(), 2);
        assert_eq!(group.rows.last().unwrap().name, "6 more episodes");
        let mut app = App::new();
        note.add.truncate(1);
        assert_eq!(note.group().unwrap().rows.len(), 3);
        app.podcast_note = Some(note);
        let body = render(&app, 126, 42);
        assert!(body.contains("12 episodes chosen"), "{body}");
        assert!(body.contains("3 new"), "{body}");
        assert!(body.contains("not synced yet"), "{body}");
        app.podcast_note.as_mut().unwrap().synced = true;
        let body = render(&app, 126, 42);
        assert!(!body.contains("not synced yet"), "{body}");
        assert!(body.contains("−2 remove"), "{body}");
        app.podcast_note.as_mut().unwrap().add.clear();
        app.podcast_note.as_mut().unwrap().remove.clear();
        assert!(app.podcast_note.as_ref().unwrap().group().is_none());
    }
}
