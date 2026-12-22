//! Which episodes go on one player, and why.
//!
//! [`PodcastSelection`] is saved per player in `sync.json`
//! (`devices.<id>.podcasts`), by podcast id, so no feed address is in it.
//! Like a music `Selection` it is rules, not a list, so new episodes are
//! picked up. For each episode the first that applies wins: left out by hand,
//! picked by hand, half played, the podcast's rule.
//!
//! Only podcasts with a rule for this player are touched: the rest of what
//! is on it is left alone, as is any episode the catalog does not know.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::Episode;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// The newest `count` unplayed: news and talk.
    #[default]
    NewestUnplayed,
    /// The oldest `count` unplayed: stories told in order.
    NextUnplayed,
    AllUnplayed,
    /// Only what is picked by hand.
    PickedOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowRule {
    #[serde(default)]
    pub rule: Rule,
    /// For the newest and next rules.
    #[serde(default = "default_count")]
    pub count: u32,
    /// Off this player for now; the rule is kept for when it is back on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// Episode ids. These stay on until unpicked, played or not.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pick: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub skip: BTreeSet<String>,
}

fn default_count() -> u32 {
    3
}

impl Default for ShowRule {
    fn default() -> Self {
        Self {
            rule: Rule::default(),
            count: default_count(),
            off: false,
            pick: BTreeSet::new(),
            skip: BTreeSet::new(),
        }
    }
}

impl ShowRule {
    /// `space` on an episode: picks it, or undoes a pick or a skip.
    pub fn toggle_pick(&mut self, id: &str) {
        if !self.pick.remove(id) && !self.skip.remove(id) {
            self.pick.insert(id.into());
        }
    }

    /// `x` on an episode: leaves it out, or stops leaving it out.
    pub fn toggle_skip(&mut self, id: &str) {
        self.pick.remove(id);
        if !self.skip.remove(id) {
            self.skip.insert(id.into());
        }
    }

    pub fn describe(&self) -> String {
        let n = self.count;
        match self.rule {
            Rule::NewestUnplayed => format!("{n} newest unplayed"),
            Rule::NextUnplayed => format!("next {n} unplayed, in order"),
            Rule::AllUnplayed => "all unplayed".into(),
            Rule::PickedOnly => "only episodes you pick".into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PodcastSelection {
    /// The most space podcasts may take, in GB as the other limits count
    /// them (1024³ bytes); 0 = no limit.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_gb: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shows: BTreeMap<String, ShowRule>,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

impl PodcastSelection {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Why {
    // on the player
    Picked,
    HalfPlayed,
    Rule,
    // off it
    Played,
    LeftOut,
    /// The podcast is turned off for this player.
    ShowOff,
    /// Unplayed, but others come first by the rule.
    PastRule,
    /// Wanted, but podcasts have no space left.
    NoRoom,
}

impl Why {
    pub fn text(self) -> &'static str {
        match self {
            Why::Picked => "picked",
            Why::HalfPlayed => "half played",
            Why::Rule => "rule",
            Why::Played => "played",
            Why::LeftOut => "left out",
            Why::ShowOff => "podcast off",
            Why::PastRule => "past rule",
            Why::NoRoom => "no room",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Add,
    Keep,
    Remove,
    /// Not on the player, and stays off.
    Leave,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub show: String,
    pub episode: String,
    pub action: Action,
    pub why: Why,
    pub bytes: u64,
    pub length_s: u32,
}

/// What a sync would do with the episodes of the podcasts this player has a
/// rule for: every episode, in the order given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub decisions: Vec<Decision>,
}

impl Plan {
    pub fn with(&self, action: Action) -> impl Iterator<Item = &Decision> {
        self.decisions.iter().filter(move |d| d.action == action)
    }

    pub fn wanted(&self) -> impl Iterator<Item = &Decision> {
        self.decisions
            .iter()
            .filter(|d| matches!(d.action, Action::Add | Action::Keep))
    }

    /// The space podcasts will take, which music then does without.
    pub fn bytes(&self) -> u64 {
        self.wanted().map(|d| d.bytes).sum()
    }

    pub fn listening_s(&self) -> u64 {
        self.wanted().map(|d| u64::from(d.length_s)).sum()
    }

    pub fn no_room(&self) -> usize {
        self.decisions
            .iter()
            .filter(|d| d.why == Why::NoRoom)
            .count()
    }
}

/// Plans one player. `episodes` holds each podcast's episodes; `on_player`
/// the `(podcast, episode)` ids on it now; `space` the bytes podcasts may
/// take, counting what those on it now take (`None` = no limit but
/// [`PodcastSelection::max_gb`]).
pub fn plan(
    selection: &PodcastSelection,
    episodes: &[Episode],
    on_player: &HashSet<(String, String)>,
    space: Option<u64>,
) -> Plan {
    let mut limit = space.unwrap_or(u64::MAX);
    if selection.max_gb > 0.0 {
        limit = limit.min((selection.max_gb * 1024.0 * 1024.0 * 1024.0) as u64);
    }
    let is_on = |e: &Episode| on_player.contains(&(e.show.clone(), e.id.clone()));

    let mut by_show: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in episodes.iter().enumerate() {
        by_show.entry(&e.show).or_default().push(i);
    }
    let mut whys: Vec<Option<Why>> = vec![None; episodes.len()];
    // who gets space first: a lower number, then the podcast's next in line
    let mut queue: Vec<((u8, usize), usize)> = Vec::new();
    for (show, rule) in &selection.shows {
        let Some(mine) = by_show.get(show.as_str()) else {
            continue;
        };
        let mut line = Vec::new();
        for &i in mine {
            let e = &episodes[i];
            let why = if rule.off {
                Why::ShowOff
            } else if rule.skip.contains(&e.id) {
                Why::LeftOut
            } else if rule.pick.contains(&e.id) {
                Why::Picked
            } else if e.played {
                Why::Played
            } else {
                // one its feed has dropped may no longer download, so it
                // takes no place in the rule unless it is here already
                if e.in_feed || is_on(e) || !e.file.is_empty() {
                    line.push(i);
                }
                Why::PastRule
            };
            whys[i] = Some(why);
        }
        // newest first; undated ones in the feed's order
        line.sort_by_key(|&i| {
            (
                std::cmp::Reverse(episodes[i].published),
                episodes[i].feed_order,
            )
        });
        if rule.rule == Rule::NextUnplayed {
            line.reverse();
        }
        let count = match rule.rule {
            Rule::NewestUnplayed | Rule::NextUnplayed => rule.count as usize,
            Rule::AllUnplayed => usize::MAX,
            Rule::PickedOnly => 0,
        };
        for (place, &i) in line.iter().enumerate() {
            if place < count {
                whys[i] = Some(Why::Rule);
                queue.push(((2, place), i));
            } else if episodes[i].half_played() && is_on(&episodes[i]) {
                whys[i] = Some(Why::HalfPlayed);
            }
        }
        for &i in mine {
            // what is picked or half played and here already is never put
            // off for want of space
            let on = is_on(&episodes[i]);
            let kept = on && episodes[i].half_played();
            match whys[i] {
                Some(Why::HalfPlayed) => queue.push(((0, 0), i)),
                Some(Why::Picked) => queue.push(((u8::from(!on), 0), i)),
                Some(Why::Rule) if kept => {
                    queue.retain(|(_, q)| *q != i);
                    queue.push(((0, 0), i));
                }
                _ => {}
            }
        }
    }
    queue.sort();
    let mut used: u64 = 0;
    for ((turn, _), i) in queue {
        let bytes = episodes[i].bytes();
        if turn == 0 || used.saturating_add(bytes) <= limit {
            used = used.saturating_add(bytes);
        } else {
            whys[i] = Some(Why::NoRoom);
        }
    }

    let decisions = episodes
        .iter()
        .zip(whys)
        .filter_map(|(e, why)| {
            let why = why?;
            let wanted = matches!(why, Why::Picked | Why::HalfPlayed | Why::Rule);
            Some(Decision {
                show: e.show.clone(),
                episode: e.id.clone(),
                action: match (wanted, is_on(e)) {
                    (true, false) => Action::Add,
                    (true, true) => Action::Keep,
                    (false, true) => Action::Remove,
                    (false, false) => Action::Leave,
                },
                why,
                bytes: e.bytes(),
                length_s: e.length_s,
            })
        })
        .collect();
    Plan { decisions }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    /// Episodes `1` (oldest) to `n`, 100 bytes and 60 s each.
    fn show(id: &str, n: i64) -> Vec<Episode> {
        (1..=n)
            .map(|day| Episode {
                show: id.into(),
                id: day.to_string(),
                published: day,
                size: 100,
                length_s: 60,
                in_feed: true,
                ..Default::default()
            })
            .collect()
    }

    fn rule(rule: Rule, count: u32) -> ShowRule {
        ShowRule {
            rule,
            count,
            ..Default::default()
        }
    }

    fn select(shows: &[(&str, ShowRule)]) -> PodcastSelection {
        PodcastSelection {
            max_gb: 0.0,
            shows: shows
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        }
    }

    fn on(ids: &[&str]) -> HashSet<(String, String)> {
        ids.iter()
            .map(|i| ("a".to_string(), i.to_string()))
            .collect()
    }

    fn ids(plan: &Plan, action: Action) -> Vec<String> {
        plan.with(action).map(|d| d.episode.clone()).collect()
    }

    fn why(plan: &Plan, id: &str) -> (Action, Why) {
        let d = plan.decisions.iter().find(|d| d.episode == id).unwrap();
        (d.action, d.why)
    }

    #[test]
    fn each_rule_takes_its_episodes() {
        let mut eps = show("a", 5);
        eps[4].played = true;
        for (r, want) in [
            (rule(Rule::NewestUnplayed, 2), vec!["3", "4"]),
            (rule(Rule::NextUnplayed, 2), vec!["1", "2"]),
            (rule(Rule::AllUnplayed, 2), vec!["1", "2", "3", "4"]),
            (rule(Rule::PickedOnly, 2), vec![]),
        ] {
            let p = plan(&select(&[("a", r.clone())]), &eps, &on(&[]), None);
            assert_eq!(ids(&p, Add), want, "{r:?}");
        }
    }

    #[test]
    fn a_new_episode_takes_the_oldest_ones_place() {
        let sel = select(&[("a", rule(Rule::NewestUnplayed, 2))]);
        let p = plan(&sel, &show("a", 4), &on(&["2", "3"]), None);
        assert_eq!(why(&p, "4"), (Add, Why::Rule));
        assert_eq!(why(&p, "3"), (Keep, Why::Rule));
        assert_eq!(why(&p, "2"), (Remove, Why::PastRule));
        assert_eq!(why(&p, "1"), (Leave, Why::PastRule));
        assert_eq!((p.bytes(), p.listening_s()), (200, 120));
    }

    #[test]
    fn hand_choices_beat_everything() {
        let mut eps = show("a", 5);
        eps[0].played = true;
        eps[1].played = true;
        eps[4].position_ms = 600_000;
        let mut r = rule(Rule::NewestUnplayed, 1);
        r.toggle_pick("1");
        r.toggle_skip("5");
        let p = plan(&select(&[("a", r)]), &eps, &on(&["1", "2", "5"]), None);
        assert_eq!(why(&p, "1"), (Keep, Why::Picked));
        assert_eq!(why(&p, "2"), (Remove, Why::Played));
        assert_eq!(why(&p, "5"), (Remove, Why::LeftOut));
        // what is left out gives its place to the next
        assert_eq!(why(&p, "4"), (Add, Why::Rule));
    }

    #[test]
    fn a_half_played_episode_stays_but_is_not_sent_elsewhere() {
        let mut eps = show("a", 5);
        eps[0].position_ms = 600_000;
        eps[1].position_ms = 5_000; // started by accident
        let sel = select(&[("a", rule(Rule::NewestUnplayed, 2))]);
        let p = plan(&sel, &eps, &on(&["1", "2"]), None);
        assert_eq!(why(&p, "1"), (Keep, Why::HalfPlayed));
        assert_eq!(why(&p, "2"), (Remove, Why::PastRule));
        assert_eq!(
            why(&plan(&sel, &eps, &on(&[]), None), "1"),
            (Leave, Why::PastRule)
        );
        // it is not dropped for want of space either
        let p = plan(&sel, &eps, &on(&["1"]), Some(50));
        assert_eq!(why(&p, "1"), (Keep, Why::HalfPlayed));
        assert_eq!(why(&p, "5"), (Leave, Why::NoRoom));
        // inside the rule it keeps its place and counts once
        eps[4].position_ms = 600_000;
        let p = plan(&sel, &eps, &on(&["5"]), Some(100));
        assert_eq!(why(&p, "5"), (Keep, Why::Rule));
        assert_eq!((p.bytes(), p.no_room()), (100, 1));
    }

    #[test]
    fn podcasts_without_a_rule_are_left_alone() {
        let mut eps = show("a", 2);
        eps.extend(show("b", 2));
        let mut there = on(&["1", "gone from the catalog"]);
        there.insert(("b".into(), "1".into()));
        let p = plan(
            &select(&[("a", rule(Rule::PickedOnly, 0))]),
            &eps,
            &there,
            None,
        );
        assert!(p.decisions.iter().all(|d| d.show == "a"));
        assert_eq!(ids(&p, Remove), ["1"]);
        assert!(plan(&PodcastSelection::default(), &eps, &there, None)
            .decisions
            .is_empty());
    }

    #[test]
    fn turning_a_podcast_off_takes_it_off_and_keeps_its_rule() {
        let mut r = rule(Rule::NewestUnplayed, 2);
        r.pick.insert("1".into());
        r.off = true;
        let p = plan(&select(&[("a", r)]), &show("a", 3), &on(&["1", "3"]), None);
        assert_eq!(ids(&p, Remove), ["1", "3"]);
        assert_eq!(p.wanted().count(), 0);
    }

    #[test]
    fn space_goes_to_picks_then_round_the_podcasts() {
        let mut eps = show("a", 3);
        eps.extend(show("b", 3));
        let mut b = rule(Rule::NewestUnplayed, 3);
        b.pick.insert("1".into());
        let mut sel = select(&[("a", rule(Rule::NewestUnplayed, 3)), ("b", b)]);
        let got = |p: &Plan| -> Vec<(String, String)> {
            p.wanted()
                .map(|d| (d.show.clone(), d.episode.clone()))
                .collect()
        };
        let want: Vec<(String, String)> = [("a", "3"), ("b", "1"), ("b", "3")]
            .map(|(s, e)| (s.into(), e.into()))
            .to_vec();
        let p = plan(&sel, &eps, &on(&[]), Some(300));
        assert_eq!(got(&p), want);
        assert_eq!(p.no_room(), 3);
        // the player's own limit counts too, whichever is less
        sel.max_gb = 300.5 / (1024.0 * 1024.0 * 1024.0);
        assert_eq!(got(&plan(&sel, &eps, &on(&[]), None)), want);
    }

    #[test]
    fn an_episode_its_feed_dropped_takes_no_place_unless_it_is_here() {
        let mut eps = show("a", 4);
        eps[3].in_feed = false;
        let sel = select(&[("a", rule(Rule::NewestUnplayed, 1))]);
        assert_eq!(ids(&plan(&sel, &eps, &on(&[]), None), Add), ["3"]);
        assert_eq!(ids(&plan(&sel, &eps, &on(&["4"]), None), Keep), ["4"]);
        eps[3].file = "a/4.mp3".into();
        assert_eq!(ids(&plan(&sel, &eps, &on(&[]), None), Add), ["4"]);
    }

    #[test]
    fn undated_episodes_go_by_the_feeds_order() {
        let mut eps = show("a", 3);
        for (order, e) in eps.iter_mut().enumerate() {
            e.published = 0;
            e.feed_order = order as u32;
        }
        let first = |r| {
            ids(
                &plan(&select(&[("a", rule(r, 1))]), &eps, &on(&[]), None),
                Add,
            )
        };
        assert_eq!(first(Rule::NewestUnplayed), ["1"]);
        assert_eq!(first(Rule::NextUnplayed), ["3"]);
    }

    #[test]
    fn saved_as_the_plan_shows_it() {
        let json = r#"{"max_gb":2.0,"shows":{"a41f":{"rule":"next_unplayed","count":2,"pick":["g-12"],"skip":["g-9"]}}}"#;
        let sel: PodcastSelection = serde_json::from_str(json).unwrap();
        assert_eq!(sel.shows["a41f"].rule, Rule::NextUnplayed);
        assert_eq!(serde_json::to_string(&sel).unwrap(), json);
        let sel: PodcastSelection = serde_json::from_str(r#"{"shows":{"x":{}}}"#).unwrap();
        assert_eq!(sel.shows["x"], ShowRule::default());
        // a player without podcasts keeps its settings file as it was
        let profile = serde_json::to_string(&crate::walkman::DeviceProfile::default()).unwrap();
        assert!(!profile.contains("podcasts"));
    }

    #[test]
    fn space_and_x_undo_each_other() {
        let mut r = ShowRule::default();
        r.toggle_pick("1");
        r.toggle_skip("1");
        assert!(r.pick.is_empty() && r.skip.contains("1"));
        r.toggle_pick("1");
        assert!(r.pick.is_empty() && r.skip.is_empty());
        r.toggle_skip("1");
        r.toggle_skip("1");
        assert_eq!(r, ShowRule::default());
    }
}
