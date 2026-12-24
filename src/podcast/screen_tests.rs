use super::super::feed::tests::{item, rss};
use super::super::feed::Item;
use super::super::testserver::{response, serve};
use super::super::OnPlayer;
use super::*;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use std::time::{Duration, Instant};

struct Setup {
    dir: tempfile::TempDir,
    s: PodcastScreen,
}

const DAY: i64 = 86_400;

/// Two podcasts of five episodes each; "Copper & Reed" has a rule for the 2
/// newest, episode 3 is on the player and half played.
fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::default();
    let (copper, _) = store
        .follow("https://copper.example/rss", "Copper & Reed")
        .unwrap();
    let (tide, _) = store
        .follow("https://tide.example/rss", "The Tide")
        .unwrap();
    for p in &mut store.podcasts {
        p.checked = clock::secs() - 480;
        p.author = "Dara Finch".into();
    }
    let path = dir.path().join("c.sqlite");
    let mut cat = Catalog::open(Some(&path)).unwrap();
    for show in [&copper, &tide] {
        let items: Vec<Item> = (1..=5)
            .rev()
            .map(|n| Item {
                guid: format!("g{n}"),
                url: format!("https://x.example/{n}.mp3"),
                title: format!("Episode {n}"),
                description: "An evening in the old customs house. ".repeat(12),
                published: clock::secs() - (6 - n) * DAY,
                length_s: 3000,
                size: 1 << 20,
            })
            .collect();
        cat.merge_podcast_episodes(show, &items, 1).unwrap();
    }
    cat.read_podcast_player(
        "zune",
        &[OnPlayer {
            show: copper.clone(),
            episode: "g3".into(),
            position_ms: 1_450_000,
            ..Default::default()
        }],
    )
    .unwrap();
    store.save_to(&dir.path().join("podcasts.json")).unwrap();
    let mut player = Player {
        name: "Blue Zune".into(),
        serial: "zune".into(),
        budget: 100 << 20,
        music: 40 << 20,
        ..Default::default()
    };
    player.rules.shows.insert(
        copper,
        ShowRule {
            count: 2,
            ..Default::default()
        },
    );
    let s = PodcastScreen::open_at(player, dir.path().join("podcasts.json"), Some(&path), None)
        .unwrap();
    Setup { dir, s }
}

fn press(s: &mut PodcastScreen, keys: &str) -> Outcome {
    let mut last = Outcome::Stay;
    for c in keys.chars() {
        let code = match c {
            '⏎' => KeyCode::Enter,
            '⌫' => KeyCode::Backspace,
            '⇥' => KeyCode::Tab,
            '␛' => KeyCode::Esc,
            '→' => KeyCode::Right,
            '↓' => KeyCode::Down,
            c => KeyCode::Char(c),
        };
        last = s.key(KeyEvent::from(code));
    }
    last
}

fn chosen(s: &PodcastScreen) -> Vec<String> {
    s.listed()
        .into_iter()
        .filter(|&i| s.is_chosen(i))
        .map(|i| s.episodes[i].id.clone())
        .collect()
}

fn screen(s: &PodcastScreen, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|f| crate::podcast::draw::draw(f, f.area(), s, &mut Default::default()))
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..h)
        .map(|y| {
            let line: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
            line.trim_end().to_string() + "\n"
        })
        .collect()
}

/// Polls until the background work is done.
fn wait(s: &mut PodcastScreen) -> Outcome {
    let start = Instant::now();
    let mut out = Outcome::Stay;
    while s.working() {
        assert!(start.elapsed() < Duration::from_secs(20), "still working");
        std::thread::sleep(Duration::from_millis(5));
        let next = s.poll();
        if next != Outcome::Stay {
            out = next;
        }
    }
    out
}

#[test]
fn space_puts_a_podcast_on_and_off_and_keeps_its_rule() {
    let mut t = setup();
    assert_eq!(t.s.podcast().unwrap().title, "Copper & Reed");
    assert_eq!(chosen(&t.s), ["g5", "g4", "g3"]);
    press(&mut t.s, " ");
    assert!(chosen(&t.s).is_empty() && t.s.dirty());
    press(&mut t.s, " ");
    assert_eq!(chosen(&t.s).len(), 3);
    assert!(!t.s.dirty(), "back as it was");
    // one with no rule gets the usual one
    press(&mut t.s, "j ");
    assert_eq!(chosen(&t.s), ["g5", "g4", "g3"]);
}

#[test]
fn space_on_an_episode_always_flips_its_box() {
    let mut t = setup();
    press(&mut t.s, "⏎");
    for _ in 0..5 {
        let i = t.s.current_episode().unwrap();
        for _ in 0..4 {
            let was = t.s.is_chosen(i);
            press(&mut t.s, " ");
            assert_ne!(t.s.is_chosen(i), was, "{}", t.s.episodes[i].id);
        }
        // four presses leave the rule's own choice
        press(&mut t.s, "j");
    }
    assert!(!t.s.dirty(), "{:?}", t.s.rules);
    // picking from a podcast that is not on the player brings only that one
    press(&mut t.s, "⌫j⏎jj ");
    assert_eq!(chosen(&t.s), ["g3"]);
    // one that is off says so, and changes nothing
    press(&mut t.s, "⌫ ⏎ ");
    assert!(t.s.note.is_err());
    assert!(chosen(&t.s).is_empty());
}

#[test]
fn x_leaves_out_and_the_next_one_moves_up() {
    let mut t = setup();
    press(&mut t.s, "⏎x");
    assert_eq!(chosen(&t.s), ["g4", "g3"]);
    press(&mut t.s, "jjx");
    assert_eq!(
        chosen(&t.s),
        ["g4", "g2"],
        "left out by hand, half played or not"
    );
    press(&mut t.s, "x");
    assert_eq!(chosen(&t.s), ["g4", "g3"]);
}

#[test]
fn marking_played_is_saved_at_once() {
    let mut t = setup();
    press(&mut t.s, "⏎m");
    assert_eq!(chosen(&t.s), ["g4", "g3"]);
    assert!(!t.s.dirty(), "not a change of rules");
    let id = t.s.podcast().unwrap().id.clone();
    assert!(t.s.catalog.podcast_episodes(&id)[0].played);
    press(&mut t.s, "m");
    assert_eq!(chosen(&t.s), ["g5", "g4", "g3"]);
}

#[test]
fn the_rule_popup_shows_what_it_would_do_before_it_does() {
    let mut t = setup();
    press(&mut t.s, "n→");
    let Overlay::Rule(b) = &t.s.overlay else {
        panic!("no popup")
    };
    assert_eq!((b.choice, b.count, b.outcome.len()), (0, 3, 3));
    assert!(!t.s.dirty());
    press(&mut t.s, "␛");
    assert!(!t.s.dirty());
    press(&mut t.s, "n↓⏎"); // next 2, oldest first
    assert_eq!(
        chosen(&t.s),
        ["g3", "g2", "g1"],
        "3 is half played and stays"
    );
    press(&mut t.s, "n↓↓↓⏎"); // not on this player
    assert!(chosen(&t.s).is_empty());
}

#[test]
fn leaving_with_changes_asks_first() {
    let mut t = setup();
    assert_eq!(press(&mut t.s, "␛"), Outcome::Leave);
    assert_eq!(press(&mut t.s, " ␛"), Outcome::Stay);
    assert_eq!(press(&mut t.s, "n"), Outcome::Stay);
    let Outcome::Save { rules, leave } = press(&mut t.s, "␛s") else {
        panic!("not saved")
    };
    assert!(leave && rules == t.s.rules);
    t.s.saved(rules);
    assert!(!t.s.dirty());
    assert_eq!(press(&mut t.s, " ␛y"), Outcome::Leave);
}

#[test]
fn filters_narrow_a_pane_and_esc_clears_them() {
    let mut t = setup();
    press(&mut t.s, "/tide⏎");
    assert_eq!(t.s.podcast().unwrap().title, "The Tide");
    assert_eq!(t.s.rows().len(), 1);
    press(&mut t.s, "⏎/ 4⏎");
    assert_eq!(t.s.listed().len(), 1);
    assert_eq!(press(&mut t.s, "␛"), Outcome::Stay);
    assert_eq!(t.s.listed().len(), 5);
    // a filter that hides everything is safe to press keys on
    press(&mut t.s, "/zzz⏎ xmn⏎");
    press(&mut t.s, "␛⌫␛/zzz⏎ ndr⏎jk");
    assert!(t.s.rows().is_empty());
    for w in [60, 126] {
        assert!(screen(&t.s, w, 30).contains("No matches"));
    }
}

#[test]
fn unfollowing_asks_and_keeps_the_rule() {
    let mut t = setup();
    press(&mut t.s, "dn");
    assert_eq!(t.s.store.podcasts.len(), 2);
    press(&mut t.s, "dy");
    assert_eq!(t.s.store.podcasts.len(), 1);
    assert_eq!(t.s.rules.shows.len(), 1);
    let saved = Store::load_from(&t.dir.path().join("podcasts.json")).unwrap();
    assert_eq!(saved, t.s.store);
    press(&mut t.s, "jdy");
    assert!(t.s.store.podcasts.is_empty());
    press(&mut t.s, "⏎ xnmur/␛");
    assert!(screen(&t.s, 126, 42).contains("No podcasts yet"));
}

#[test]
fn unfollowing_can_take_the_episodes_off() {
    let mut t = setup();
    press(&mut t.s, "d");
    assert!(screen(&t.s, 80, 30).contains("take its episodes off"));
    press(&mut t.s, "t");
    assert_eq!(t.s.store.podcasts.len(), 1);
    assert!(t.s.dirty() && t.s.rules.shows.values().all(|r| r.off));
    // nothing of this one is on the player
    press(&mut t.s, "d");
    assert!(!screen(&t.s, 80, 30).contains("take its episodes off"));
    press(&mut t.s, "t");
    assert_eq!(t.s.store.podcasts.len(), 1);
}

#[test]
fn a_feed_is_read_before_it_is_followed() {
    let two = rss(&(item("b", "B", "https://a.example/b.mp3", 2)
        + &item("a", "A", "https://a.example/a.mp3", 1)));
    let (base, _) = serve(move |path, _| match path {
        "/rss" => response("200 OK", &[], two.as_bytes()),
        _ => response("200 OK", &[], b"<html>hello</html>"),
    });
    let mut t = setup();
    press(&mut t.s, " "); // an unsaved change
    press(&mut t.s, &format!("+{base}/page⏎"));
    assert_eq!(wait(&mut t.s), Outcome::Stay);
    assert_eq!(t.s.store.podcasts.len(), 2);
    assert!(screen(&t.s, 126, 42).contains("web page"));
    press(&mut t.s, "␛");

    press(&mut t.s, &format!("+{base}/rss⏎"));
    let Outcome::Save { rules, leave } = wait(&mut t.s) else {
        panic!("its rule is not saved")
    };
    assert!(!leave);
    let id = t.s.podcast().unwrap().id.clone();
    assert_eq!(t.s.podcast().unwrap().title, "Salt & Tide");
    assert_eq!(rules.shows[&id], ShowRule::default());
    assert!(
        !rules.shows.values().any(|r| r.off),
        "the unsaved change is not saved with it"
    );
    assert!(t.s.dirty());
    assert_eq!(chosen(&t.s), ["b", "a"]);
    assert_eq!(t.s.new_in(&id), 0, "its back catalogue is not new");
    // again: goes to it, adds nothing
    press(&mut t.s, &format!("+{base}/rss⏎"));
    wait(&mut t.s);
    assert_eq!(t.s.store.podcasts.len(), 3);
    assert!(t.s.note.as_ref().is_ok_and(|n| n.contains("already")));
}

#[test]
fn closing_the_popup_cancels_the_add() {
    let body = rss(&item("a", "A", "https://a.example/a.mp3", 1));
    let (base, _) = serve(move |_, _| {
        std::thread::sleep(Duration::from_millis(100));
        response("200 OK", &[], body.as_bytes())
    });
    let mut t = setup();
    press(&mut t.s, &format!("+{base}/rss⏎␛+"));
    wait(&mut t.s);
    assert_eq!(t.s.store.podcasts.len(), 2);
}

#[test]
fn an_opml_file_is_followed_but_does_not_fill_the_player() {
    let mut t = setup();
    let body = rss(&item("a", "A", "https://a.example/a.mp3", 1));
    let (base, _) = serve(move |_, _| response("200 OK", &[], body.as_bytes()));
    let file = t.dir.path().join("my list.opml");
    std::fs::write(
        &file,
        format!(
            "<opml><body><outline text='One' xmlUrl='{base}/1'/><outline text='Two' xmlUrl='{base}/2'/>\
             <outline text='Known' xmlUrl='http://tide.example/rss'/></body></opml>"
        ),
    )
    .unwrap();
    press(&mut t.s, &format!("o{}⏎", file.display()));
    assert_eq!(t.s.store.podcasts.len(), 4);
    assert!(t
        .s
        .note
        .as_ref()
        .unwrap()
        .contains("2 more, 1 followed already"));
    wait(&mut t.s);
    assert_eq!(t.s.rules.shows.len(), 1);
    assert!(t.s.fresh.is_empty());
    assert!(t.s.store.podcasts.iter().all(|p| p.checked > 0));
    press(&mut t.s, "o/no/such.opml⏎");
    assert!(screen(&t.s, 126, 42).contains("no such file"));
}

#[test]
fn new_episodes_gather_until_their_podcast_is_opened() {
    let mut t = setup();
    let id = t.s.podcast().unwrap().id.clone();
    let mut items = vec![Item {
        guid: "g6".into(),
        url: "https://x.example/6.mp3".into(),
        title: "Episode 6".into(),
        published: clock::secs(),
        length_s: 60,
        ..Default::default()
    }];
    items.extend((1..=5).map(|n| Item {
        guid: format!("g{n}"),
        url: format!("https://x.example/{n}.mp3"),
        title: format!("Episode {n}"),
        published: clock::secs() - (6 - n) * DAY,
        ..Default::default()
    }));
    t.s.catalog
        .merge_podcast_episodes(&id, &items, clock::secs() + 5)
        .unwrap();
    t.s.reload();
    assert_eq!(t.s.new_in(&id), 1);
    press(&mut t.s, "k");
    assert_eq!(t.s.current_row(), Some(Row::New));
    assert_eq!(t.s.listed().len(), 1);
    assert!(screen(&t.s, 160, 42).contains("Episode 6 · Copper & Reed"));
    // the podcast's rule is one key away from here too
    press(&mut t.s, "⏎n");
    assert!(matches!(&t.s.overlay, Overlay::Rule(b) if b.show == id));
    press(&mut t.s, "␛⌫j⏎");
    assert_eq!(t.s.new_in(&id), 1, "still marked while it is open");
    press(&mut t.s, "⌫");
    assert_eq!(t.s.new_in(&id), 0);
}

#[test]
fn draws_at_every_size_with_every_popup() {
    let mut t = setup();
    for (w, h) in [(1, 1), (20, 5), (60, 16), (80, 24), (126, 42), (200, 60)] {
        for keys in ["", "⏎", "⌫?", "␛n", "␛+", "␛d", "n ␛", "n ⌫"] {
            press(&mut t.s, keys);
            screen(&t.s, w, h);
        }
        // search results
        press(&mut t.s, "+");
        if let Overlay::Add(b) = &mut t.s.overlay {
            b.hits = vec![
                Hit {
                    title: "日本語 🎅🏻".into(),
                    ..Default::default()
                };
                30
            ];
            b.in_list = true;
            b.cursor = 20;
        }
        screen(&t.s, w, h);
        press(&mut t.s, "␛");
    }
}

#[test]
fn says_when_a_player_gets_no_podcasts() {
    let mut t = setup();
    for (w, why) in [(80, "Not copied yet"), (126, "Not copied yet"), (80, "")] {
        t.s.player.not_synced = why;
        let text = screen(&t.s, w, 42);
        assert_eq!(text.contains("Not copied yet"), !why.is_empty(), "{text}");
        assert!(text.contains(" ?  keys"), "{text}");
        assert!(text.contains(" s  save") && text.contains("Copper & Reed"));
    }
}

/// Every cover at this address is here.
fn with_cover(t: &mut Setup) -> String {
    use super::super::art::tests::{picture, wait};
    let (base, _) = serve(|_, _| response("200 OK", &[], &picture(300, 300)));
    for p in &mut t.s.store.podcasts {
        p.image = base.clone();
        p.description = Some("Guests on wind players and the rooms they play in. ".repeat(4));
    }
    t.s.covers = Covers::new(Some(t.dir.path().join("covers")), std::iter::empty());
    assert!(wait(&mut t.s.covers, &base).is_some());
    base
}

fn spots(s: &PodcastScreen, w: u16, h: u16) -> Vec<crate::termimg::Placement> {
    let mut covers = crate::podcast::draw::CoverSpots::new(Some(0.5));
    Terminal::new(TestBackend::new(w, h))
        .unwrap()
        .draw(|f| crate::podcast::draw::draw(f, f.area(), s, &mut covers))
        .unwrap();
    covers.placed.into_iter().map(|p| p.0).collect()
}

#[test]
fn the_panel_shows_its_podcasts_cover() {
    let mut t = setup();
    assert!(
        screen(&t.s, 126, 42).contains("CR"),
        "initials until it is here"
    );
    with_cover(&mut t);
    press(&mut t.s, "⏎");
    for (w, h, size) in [(126, 42, (14, 7)), (80, 24, (6, 3))] {
        let text = screen(&t.s, w, h);
        assert!(text.contains("Dara Finch · 5 episodes"), "{text}");
        assert!(text.contains("Chosen: 3 episodes"), "{text}");
        let placed = spots(&t.s, w, h);
        assert_eq!(placed.len(), 1);
        assert_eq!((placed[0].cols, placed[0].rows), size);
    }
    // a popup would have the picture on top of it
    press(&mut t.s, "?");
    assert!(spots(&t.s, 126, 42).is_empty());
    // no room: the rule alone
    press(&mut t.s, "␛");
    assert!(spots(&t.s, 60, 16).is_empty());
    assert!(screen(&t.s, 60, 16).contains("On this player"));
}

#[test]
fn search_results_show_covers() {
    let mut t = setup();
    let image = with_cover(&mut t);
    press(&mut t.s, "+");
    if let Overlay::Add(b) = &mut t.s.overlay {
        b.in_list = true;
        b.hits = (1..=9)
            .map(|n| Hit {
                title: format!("Podcast {n}"),
                author: "Ines Maro".into(),
                image: if n == 2 { String::new() } else { image.clone() },
                ..Default::default()
            })
            .collect();
    }
    let placed = spots(&t.s, 126, 42);
    assert_eq!(placed.len(), 5, "six fit, one has none");
    assert!(placed.iter().all(|p| (p.cols, p.rows) == (6, 3)));
    assert_eq!(spots(&t.s, 80, 24).len(), 3);
    for (w, h, last) in [(126, 42, "Podcast 6"), (80, 24, "Podcast 4")] {
        let text = screen(&t.s, w, h);
        assert!(text.contains(last) && text.contains("Ines Maro"), "{text}");
        assert!(
            text.contains("On Blue Zune:") && text.contains("▸"),
            "{text}"
        );
    }
    press(&mut t.s, "↓↓↓↓↓↓↓↓");
    assert!(screen(&t.s, 80, 24).contains("Podcast 9"));
}

#[test]
fn the_add_box_says_who_is_searched_and_who_failed() {
    let mut t = setup();
    press(&mut t.s, "+");
    let text = screen(&t.s, 126, 42);
    assert!(text.contains("Names go to Apple."), "{text}");
    t.s.searches = Directory::new(Some(("k".into(), "s".into()))).names();
    let text = screen(&t.s, 80, 24);
    assert!(text.contains("Apple and Podcast Index."), "{text}");

    // what an answer from one of the two leaves on screen
    let ticket = 7;
    if let Overlay::Add(b) = &mut t.s.overlay {
        b.waiting = Some(ticket);
    }
    t.s.job(move |send| {
        send(Msg::Found(
            ticket,
            Ok(Found {
                hits: vec![Hit {
                    title: "Tide".into(),
                    from_index: true,
                    ..Default::default()
                }],
                trouble: "Apple is limiting searches".into(),
            }),
        ))
    });
    wait(&mut t.s);
    let text = screen(&t.s, 126, 42);
    assert!(
        text.contains("Apple is limiting") && text.contains("Podcast Index"),
        "{text}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn screens_look_podcasts() {
    use crate::ui::snapshot::{check, LARGE, SMALL};
    let _clock = crate::util::clock::stop();
    let both = |name: &str, s: &PodcastScreen| {
        for size in [SMALL, LARGE] {
            check(name, size, |f| {
                crate::ui::theme::paint(f, f.area());
                crate::podcast::draw::draw(f, f.area(), s, &mut Default::default());
            });
        }
    };
    let mut t = setup();
    t.s.store.podcasts[1].title =
        "港のラジオ 🎙️ and a name that is far too long for its row".into();
    t.s.store.podcasts[1].error = "could not find the server (are you online?)".into();
    both("podcasts", &t.s);
    press(&mut t.s, "⏎");
    t.s.episodes[1].title = "霧の夜に聞く話 — an evening by the harbour with friends".into();
    both("podcasts-episodes", &t.s);
    press(&mut t.s, "n");
    both("podcasts-rule", &t.s);
    press(&mut t.s, "␛x");
    both("podcasts-unsaved", &t.s);
    press(&mut t.s, "?");
    both("podcasts-help", &t.s);
    press(&mut t.s, "␛");
    t.s.overlay = Overlay::Leave;
    both("podcasts-leave", &t.s);
    let id = t.s.store.podcasts[0].id.clone();
    t.s.overlay = Overlay::Unfollow(id);
    both("podcasts-unfollow", &t.s);
    // nothing fits any more
    t.s.overlay = Overlay::None;
    t.s.player.budget = 41 << 20;
    t.s.decide();
    both("podcasts-no-room", &t.s);

    t.s.overlay = Overlay::Add(AddBox {
        input: "harbour".into(),
        hits: ["The Harbour at Night", "港のラジオ", "Tide Tables"]
            .into_iter()
            .map(|title| Hit {
                title: title.into(),
                author: "Dara Finch".into(),
                feed_url: format!("https://x.example/{title}"),
                genre: "Society & Culture".into(),
                episodes: 120,
                latest: "2 Dec".into(),
                ..Default::default()
            })
            .collect(),
        in_list: true,
        cursor: 1,
        choice: 0,
        waiting: None,
        note: Ok(String::new()),
    });
    both("podcasts-add", &t.s);

    t.s.overlay = Overlay::None;
    t.s.store.podcasts.clear();
    t.s.episodes.clear();
    t.s.decided.clear();
    both("podcasts-none", &t.s);
}
