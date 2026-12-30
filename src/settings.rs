//! The Settings screen: what its rows are, moving between them, searching
//! them, and how they look. Values and what a row does are in `tui`, which
//! reads them once (`Loaded`), so that drawing never touches a disk.

use std::collections::HashMap;

use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use crate::player::PlayerKind;
use crate::ui::text::{cut, pad, tail, wrap};
use crate::ui::theme::{self, bold, fg, AMBER, CURSOR, FAINT, GREEN, GROUP, LINE, MUTED, TEXT};
use crate::ui::widgets;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Library,
    Player,
    Accounts,
    Sync,
    About,
}

impl Section {
    pub const ALL: [Section; 5] = [
        Section::Library,
        Section::Player,
        Section::Accounts,
        Section::Sync,
        Section::About,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Section::Library => "Library",
            Section::Player => "Player",
            Section::Accounts => "Accounts",
            Section::Sync => "Sync",
            Section::About => "About",
        }
    }
}

/// What ⏎ does on a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Starts something, named by the word.
    Run(&'static str),
    /// Opens another screen.
    Open,
    /// Typed in a pop-up.
    Text,
    /// Typed in a pop-up, where `-` clears it.
    Clearable,
    /// Flips at once.
    Flip,
    /// Picked from a list: `Choice::list`.
    Pick,
    /// Only shown.
    Show,
}

/// Names a row, by what is behind it. `tui` has a value and an action for each,
/// and does not compile without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingId {
    /// Typed in a pop-up.
    Typed(PromptKind),
    /// Picked from a list: `Choice::list`.
    Choice(Choice),
    /// Flips at once.
    Switch(Switch),
    /// Starts something or opens a screen.
    Job(Job),
    /// Only shown.
    Info(Info),
}

/// What the pop-up asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PromptKind {
    /// The first run's music folder, which is no row of Settings.
    #[default]
    FirstFolder,
    /// The 1Password vault to move secrets to, no row either.
    Vault,
    /// Where a Walkman on Wi-Fi is, asked from the Devices screen.
    WalkmanAddress,
    MusicFolder,
    /// Another folder of the same library.
    SecondFolder,
    PlaylistFolder,
    Excluded,
    Name,
    InternalMax,
    SdMax,
    PodcastMax,
    /// Where the player's music is, typed when it is not found.
    Internal,
    Sd,
    ZuneKeys,
    ZuneFfmpeg,
    /// How much converted music to keep.
    ZuneKeep,
    Workers,
    Account(Account),
}

/// An address, name or secret of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Account {
    ListenBrainzToken,
    ListenBrainzUrl,
    AudioMuseUrl,
    AudioMuseToken,
    NavidromeUrl,
    NavidromeKey,
    NavidromeUser,
    NavidromePassword,
    PodcastIndexKey,
    PodcastIndexSecret,
    FanartKey,
}

impl Account {
    /// Its name in the credentials file (`credentials::Credentials`).
    pub fn field(self) -> &'static str {
        match self {
            Account::ListenBrainzToken => "listenbrainz_token",
            Account::ListenBrainzUrl => "listenbrainz_url",
            Account::AudioMuseUrl => "audiomuse_url",
            Account::AudioMuseToken => "audiomuse_token",
            Account::NavidromeUrl => "navidrome_url",
            Account::NavidromeKey => "navidrome_api_key",
            Account::NavidromeUser => "navidrome_user",
            Account::NavidromePassword => "navidrome_password",
            Account::PodcastIndexKey => "podcastindex_key",
            Account::PodcastIndexSecret => "podcastindex_secret",
            Account::FanartKey => "fanart_key",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    DeviceKind,
    IpodFirmware,
    Destination,
    ZuneLossless,
    SecretStore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Switch {
    PodcastsByShow,
    SameVolume,
    UpdateCheck,
    Sync(SyncStep),
}

/// What a sync also does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyncStep {
    Likes,
    Navidrome,
    AudioMuse,
    /// On the player's profile, unlike the others.
    ListenBrainzPlays,
    PodcastFeeds,
    ArtistPictures,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Job {
    IndexLibrary,
    IndexLibraryFull,
    IndexPlayer,
    OtherPlayers,
    ChooseMusic,
    Podcasts,
    FindPlayer,
    /// Pair with a Walkman over Wi-Fi, or look whether it answers.
    WalkmanWifi,
    ForgetWalkman,
    CheckZune,
    CheckListenBrainz,
    DeleteOldCredentials,
    InstallUpdate,
    Restart,
    ReleaseNotes,
    CheckForUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Info {
    CredentialsFile,
    Version,
    DataFolder,
}

/// What decides whether a row has a use now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub ipod: bool,
    pub zune: bool,
    pub zune_hd: bool,
    pub card_slot: bool,
    /// A Walkman that was paired over Wi-Fi.
    pub paired: bool,
    /// An iPod that is, or may be, of the first three generations.
    pub early_ipod: bool,
    pub old_credentials: bool,
    /// A newer version of the app is out.
    pub update: bool,
    /// A newer version is in place, waiting for a restart.
    pub replaced: bool,
}

#[derive(Debug)]
pub struct Row {
    pub id: SettingId,
    pub section: Section,
    pub group: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    shown_for: fn(&Facts) -> bool,
}

const fn row(
    section: Section,
    group: &'static str,
    id: SettingId,
    label: &'static str,
    kind: Kind,
    help: &'static str,
) -> Row {
    Row {
        id,
        section,
        group,
        label,
        help,
        kind,
        shown_for: |_| true,
    }
}

impl Row {
    const fn only(mut self, shown_for: fn(&Facts) -> bool) -> Row {
        self.shown_for = shown_for;
        self
    }

    /// Whether it has a use for this player.
    pub fn applies(&self, facts: &Facts) -> bool {
        (self.shown_for)(facts)
    }

    fn found_by(&self, words: &str) -> bool {
        let text = format!(
            "{} {} {} {}",
            self.section.name(),
            self.group,
            self.label,
            self.help
        )
        .to_lowercase();
        words
            .to_lowercase()
            .split_whitespace()
            .all(|w| text.contains(w))
    }
}

use Kind::{Clearable, Flip, Open, Pick, Run, Show, Text};
use Section::{About, Accounts, Library, Player, Sync};

/// Every row, in the order shown.
pub const ROWS: &[Row] = &[
    row(Library, "Folders", SettingId::Typed(PromptKind::MusicFolder), "Music folder", Text,
        "Your music library: the folder with a folder for each artist. A sync copies from it and never changes the music in it."),
    row(Library, "Folders", SettingId::Typed(PromptKind::SecondFolder), "Second music folder", Clearable,
        "More music, in a folder like the first. Both are one library. Nothing syncs while either is not connected."),
    row(Library, "Folders", SettingId::Typed(PromptKind::PlaylistFolder), "Playlist folder", Text,
        "Where your .m3u and .m3u8 playlists are. It can be the same folder as your music."),
    row(Library, "What is left out", SettingId::Typed(PromptKind::Excluded), "Excluded albums", Text,
        "Albums and artists that are never copied, separated by commas."),
    row(Library, "Index", SettingId::Job(Job::IndexLibrary), "Update the index", Run("run"),
        "Reads new and changed folders, so a sync knows about them. Do this after adding music."),
    row(Library, "Index", SettingId::Job(Job::IndexLibraryFull), "Read everything again", Run("run"),
        "Goes through the whole library. Slower; use it when tags changed but the files kept their dates."),

    row(Player, "This player", SettingId::Typed(PromptKind::Name), "Name", Text, "What Media Ferry calls this player."),
    row(Player, "This player", SettingId::Job(Job::OtherPlayers), "Other players", Open,
        "The players you have used here. Opens the list to choose another."),
    row(Player, "This player", SettingId::Choice(Choice::DeviceKind), "Type", Pick,
        "Which kind of player this is. It decides how music, playlists and likes are written."),
    row(Player, "This player", SettingId::Choice(Choice::IpodFirmware), "iPod firmware", Pick,
        "The system the iPod runs. Automatic reads it from the iPod.").only(|f| f.ipod),
    row(Player, "This player", SettingId::Switch(Switch::PodcastsByShow), "List iTunes podcasts by show", Flip,
        "For 1st to 3rd generation iPods, which have no Podcasts menu: a playlist per show, and shows under Composers.")
        .only(|f| f.early_ipod),
    row(Player, "Music", SettingId::Job(Job::ChooseMusic), "Music on this player", Open,
        "Choose the artists, albums and playlists this player gets."),
    row(Player, "Music", SettingId::Job(Job::Podcasts), "Podcasts", Open,
        "Choose the shows this player gets, and how many episodes.").only(|f| f.ipod || f.zune),
    row(Player, "Music", SettingId::Job(Job::IndexPlayer), "Index the player", Run("run"),
        "Reads what is on the player now."),
    row(Player, "Storage", SettingId::Choice(Choice::Destination), "Copy music to", Pick,
        "The player's own memory or its SD card. Automatic uses the card when there is one.")
        .only(|f| f.card_slot),
    row(Player, "Storage", SettingId::Typed(PromptKind::InternalMax), "Limit, in GB", Text,
        "The most space to use in the player's own memory. 0 uses what is free."),
    row(Player, "Storage", SettingId::Typed(PromptKind::SdMax), "SD card limit, in GB", Text,
        "The most space to use on the SD card. 0 uses what is free.").only(|f| f.card_slot),
    row(Player, "Storage", SettingId::Typed(PromptKind::PodcastMax), "Podcast limit, in GB", Text,
        "The most space podcasts may use. 0 is no limit.").only(|f| f.ipod || f.zune),
    row(Player, "Connection", SettingId::Job(Job::FindPlayer), "Find the player", Run("look"),
        "Looks for the player again, and goes back to finding it by itself."),
    row(Player, "Connection", SettingId::Job(Job::WalkmanWifi), "Sync over Wi-Fi", Open,
        "For a Walkman that runs musicOS. Finds it on your network and pairs with it. The connection is not encrypted: use it on your home network only.")
        .only(|f| !f.ipod && !f.zune),
    row(Player, "Connection", SettingId::Job(Job::ForgetWalkman), "Forget it on Wi-Fi", Run("forget"),
        "Withdraws the approval you gave on the Walkman, and removes it from this computer. Asks first.")
        .only(|f| f.paired),
    row(Player, "Connection", SettingId::Typed(PromptKind::Internal), "Music folder on it", Text,
        "Where the player's music is on this computer. Found by itself; type a path only if that is wrong."),
    row(Player, "Connection", SettingId::Typed(PromptKind::Sd), "Music folder on its SD card", Text,
        "Where the SD card's music is on this computer. Found by itself.").only(|f| f.card_slot),
    row(Player, "Connection", SettingId::Switch(Switch::SameVolume), "Allow the library's own drive", Flip,
        "Syncs even if the player's folder is on the drive your library is on. Off, such a sync is refused.")
        .only(|f| !f.zune),
    row(Player, "Zune", SettingId::Job(Job::CheckZune), "Test the connection", Run("test"),
        "Opens the Zune and signs in to it. Writes nothing.").only(|f| f.zune),
    row(Player, "Zune", SettingId::Typed(PromptKind::ZuneKeys), "Key file", Clearable,
        "The key file you supply, which a Zune needs. Cleared, it is ~/.mtpz-data.").only(|f| f.zune),
    row(Player, "Zune", SettingId::Choice(Choice::ZuneLossless), "Lossless music goes on as", Pick,
        "AAC takes about a quarter of the space of WMA Lossless. Changing it sends those songs again.")
        .only(|f| f.zune),
    row(Player, "Zune", SettingId::Typed(PromptKind::ZuneFfmpeg), "ffmpeg", Clearable,
        "Converts music a Zune cannot play. Cleared, one is found for you.").only(|f| f.zune),
    row(Player, "Zune", SettingId::Typed(PromptKind::ZuneKeep), "Converted music kept, in GB", Text,
        "Kept on this computer so other syncs and Zunes need not convert it again. 0 keeps none.")
        .only(|f| f.zune),

    row(Accounts, "ListenBrainz", SettingId::Typed(PromptKind::Account(Account::ListenBrainzToken)), "Token", Clearable,
        "For likes and plays. Paste it from your ListenBrainz profile page. It is checked, then hidden."),
    row(Accounts, "ListenBrainz", SettingId::Job(Job::CheckListenBrainz), "User", Run("check"),
        "Whose token it is. Checks the saved token with the server."),
    row(Accounts, "ListenBrainz", SettingId::Typed(PromptKind::Account(Account::ListenBrainzUrl)), "Server", Clearable,
        "Only for a server of your own. Cleared, it is the public one."),
    row(Accounts, "AudioMuse", SettingId::Typed(PromptKind::Account(Account::AudioMuseUrl)), "Server", Clearable, "The address of your AudioMuse server, for its mixes."),
    row(Accounts, "AudioMuse", SettingId::Typed(PromptKind::Account(Account::AudioMuseToken)), "Token", Clearable, "Only if your AudioMuse server asks for one."),
    row(Accounts, "Navidrome", SettingId::Typed(PromptKind::Account(Account::NavidromeUrl)), "Server", Clearable,
        "The address of your Navidrome, or another OpenSubsonic server, for its playlists."),
    row(Accounts, "Navidrome", SettingId::Typed(PromptKind::Account(Account::NavidromeKey)), "API key", Clearable,
        "Made in Navidrome 0.65 or later. With one, no password is needed."),
    row(Accounts, "Navidrome", SettingId::Typed(PromptKind::Account(Account::NavidromeUser)), "User", Clearable, "Only for a server without API keys."),
    row(Accounts, "Navidrome", SettingId::Typed(PromptKind::Account(Account::NavidromePassword)), "Password", Clearable,
        "Only for a server without API keys, such as Navidrome before 0.65."),
    row(Accounts, "Podcast Index", SettingId::Typed(PromptKind::Account(Account::PodcastIndexKey)), "Key", Clearable,
        "Optional and free, from api.podcastindex.org. Podcast searches then cover it as well as Apple's directory."),
    row(Accounts, "Podcast Index", SettingId::Typed(PromptKind::Account(Account::PodcastIndexSecret)), "Secret", Clearable, "Comes with the Podcast Index key."),
    row(Accounts, "fanart.tv", SettingId::Typed(PromptKind::Account(Account::FanartKey)), "Key", Clearable,
        "Optional and free, from fanart.tv. Finds more artist pictures for a Zune HD."),
    row(Accounts, "Where secrets are kept", SettingId::Choice(Choice::SecretStore), "Keep secrets in", Pick,
        "Where tokens, keys and passwords are saved. They are copied and checked before the old ones go."),
    row(Accounts, "Where secrets are kept", SettingId::Info(Info::CredentialsFile), "Credentials file", Show,
        "Addresses and user names are always in this file. It is never on the player."),
    row(Accounts, "Where secrets are kept", SettingId::Job(Job::DeleteOldCredentials), "Old credentials file", Run("delete"),
        "From before the app was renamed. It holds accounts that differ from the ones saved now.")
        .only(|f| f.old_credentials),

    row(Sync, "Each sync also does", SettingId::Switch(Switch::Sync(SyncStep::Likes)), "Likes", Flip,
        "Brings likes on the player and on ListenBrainz together."),
    row(Sync, "Each sync also does", SettingId::Switch(Switch::Sync(SyncStep::Navidrome)), "Navidrome playlists", Flip,
        "Puts your Navidrome playlists on the iPod.").only(|f| f.ipod),
    row(Sync, "Each sync also does", SettingId::Switch(Switch::Sync(SyncStep::AudioMuse)), "AudioMuse mixes", Flip,
        "Puts AudioMuse's mixes on the iPod.").only(|f| f.ipod),
    row(Sync, "Each sync also does", SettingId::Switch(Switch::Sync(SyncStep::ListenBrainzPlays)), "ListenBrainz play counts", Flip,
        "Shows your ListenBrainz play counts on the iPod.").only(|f| f.ipod),
    row(Sync, "Each sync also does", SettingId::Switch(Switch::Sync(SyncStep::PodcastFeeds)), "Check podcast feeds", Flip,
        "Looks for new episodes of the shows on this player.").only(|f| f.ipod || f.zune),
    row(Sync, "Each sync also does", SettingId::Switch(Switch::Sync(SyncStep::ArtistPictures)), "Missing artist pictures", Flip,
        "Downloads pictures for artists your library has none for.").only(|f| f.zune_hd),
    row(Sync, "Speed", SettingId::Typed(PromptKind::Workers), "Files copied at once", Text,
        "1 suits most players. Try 2 or more for a fast SD card."),

    row(About, "Media Ferry", SettingId::Info(Info::Version), "Version", Show, "The version you are running."),
    row(About, "Updates", SettingId::Job(Job::InstallUpdate), "Install update", Run("install"),
        "Downloads and checks the new version, then puts it in place of this one. Your settings are kept.")
        .only(|f| f.update),
    row(About, "Updates", SettingId::Job(Job::Restart), "Restart Media Ferry", Run("restart"),
        "The new version is in place, and starts when you open Media Ferry again.").only(|f| f.replaced),
    row(About, "Updates", SettingId::Job(Job::ReleaseNotes), "What's new", Open, "The new version's release notes.")
        .only(|f| f.update),
    row(About, "Updates", SettingId::Job(Job::CheckForUpdate), "Check for updates", Run("check"),
        "Asks GitHub for the latest version. Nothing about you, your music or your players is sent."),
    row(About, "Updates", SettingId::Switch(Switch::UpdateCheck), "Check when it opens", Flip,
        "Looks for a new version in the background, at most once a day. It is only installed when you say so."),
    row(About, "Files", SettingId::Info(Info::DataFolder), "Data folder", Show,
        "Settings, the index of your music, logs and downloads."),
];

impl Choice {
    /// What is saved, its name, and a word about it.
    pub fn list(self) -> &'static [(&'static str, &'static str, &'static str)] {
        match self {
            Choice::DeviceKind => {
                const {
                    &[
                        (
                            PlayerKind::Cinder.name(),
                            "Cinder Walkman",
                            "NW-A50 series and others with Cinder",
                        ),
                        (
                            PlayerKind::Android.name(),
                            "Android Walkman",
                            "ZX500, A100, A300, ZX700, WM1AM2",
                        ),
                        (
                            PlayerKind::Stock.name(),
                            "Stock Walkman",
                            "NW-WM1A and others with Sony's own system",
                        ),
                        (PlayerKind::Ipod.name(), "iPod", ""),
                        (
                            PlayerKind::Zune.name(),
                            "Zune",
                            "Zune HD and the older Zunes",
                        ),
                    ]
                }
            }
            Choice::IpodFirmware => &[
                ("auto", "Automatic", "read it from the iPod"),
                ("stock", "Apple's own", ""),
                ("repriseos", "RepriseOS", ""),
                ("rockbox", "Rockbox", ""),
                ("rockwheel", "RockWheel", ""),
            ],
            Choice::Destination => &[
                ("auto", "Automatic", "the SD card when there is one"),
                ("internal", "The player's memory", ""),
                ("sd", "The SD card", ""),
            ],
            Choice::ZuneLossless => &[
                ("aac", "AAC 256k", "about a quarter of the space"),
                ("wmal", "WMA Lossless", "nothing is lost"),
            ],
            Choice::SecretStore => &[
                ("file", "The credentials file", "only you can read it"),
                (
                    "keychain",
                    "The system keychain",
                    "Keychain, or Credential Manager on Windows",
                ),
                ("1password", "1Password", "needs its command-line tool"),
            ],
        }
    }
}

/// A section's line in the left column.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub text: String,
    /// Something here needs the user.
    pub amber: bool,
}

/// Everything the screen shows, read when it opens and after a change.
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    pub facts: Facts,
    pub values: HashMap<SettingId, String>,
    pub status: [Status; 5],
}

/// An open `Kind::Pick` list.
#[derive(Clone, Debug)]
pub struct Choosing {
    pub row: &'static Row,
    list: Choice,
    pub at: usize,
}

/// Where the user is on the screen. Kept while the app runs, so Settings opens
/// where it was left.
#[derive(Clone, Debug, Default)]
pub struct Page {
    section: Section,
    /// The highlighted row of each section, by id: rows come and go.
    rows: [Option<SettingId>; 5],
    query: String,
    /// Keys go to the search field.
    typing: bool,
    /// The highlighted search result.
    found: Option<SettingId>,
    pub choosing: Option<Choosing>,
    pub loaded: Option<Loaded>,
}

/// What a key asks `tui` to do.
#[derive(Debug)]
pub enum Act {
    Nothing,
    Leave,
    /// ⏎ on this row.
    Change(&'static Row),
    /// This was picked from the list.
    Picked(Choice, &'static str),
}

impl Page {
    /// Goes to a row, and its section.
    pub fn go_to(&mut self, id: SettingId) {
        if let Some(row) = ROWS.iter().find(|r| r.id == id) {
            self.query.clear();
            self.typing = false;
            self.section = row.section;
            self.rows[row.section as usize] = Some(row.id);
        }
    }

    pub fn section(&self) -> Section {
        self.section
    }

    pub fn shown(&self, facts: &Facts) -> Vec<&'static Row> {
        let searching = !self.query.trim().is_empty();
        ROWS.iter()
            .filter(|r| r.applies(facts))
            .filter(|r| match searching {
                true => r.found_by(&self.query),
                false => r.section == self.section,
            })
            .collect()
    }

    /// The highlighted row's place in `shown`; the first when it is gone.
    fn at(&self, shown: &[&Row]) -> usize {
        let id = match self.query.trim().is_empty() {
            true => self.rows[self.section as usize],
            false => self.found,
        };
        shown.iter().position(|r| Some(r.id) == id).unwrap_or(0)
    }

    fn highlight(&mut self, row: Option<&&'static Row>) {
        let id = row.map(|r| r.id);
        if self.query.trim().is_empty() {
            self.rows[self.section as usize] = id;
        } else {
            self.found = id;
        }
    }

    fn open_section(&mut self, section: Section) {
        self.query.clear();
        self.typing = false;
        self.section = section;
    }

    /// Opens a row's list, at what is saved.
    pub fn choose(&mut self, row: &'static Row, current: &str) {
        let SettingId::Choice(list) = row.id else {
            return;
        };
        let at = list.list().iter().position(|(value, ..)| *value == current);
        self.choosing = Some(Choosing {
            row,
            list,
            at: at.unwrap_or(0),
        });
    }

    pub fn key(&mut self, code: KeyCode, facts: &Facts) -> Act {
        if self.choosing.is_some() {
            return self.key_in_list(code);
        }
        if self.typing {
            match code {
                KeyCode::Esc => {
                    self.query.clear();
                    self.typing = false;
                }
                KeyCode::Enter | KeyCode::Down => self.typing = false,
                KeyCode::Backspace => {
                    self.query.pop();
                    self.found = None;
                }
                KeyCode::Char(c) if !c.is_control() => {
                    self.query.push(c);
                    self.found = None;
                }
                _ => {}
            }
            return Act::Nothing;
        }
        let shown = self.shown(facts);
        let at = self.at(&shown);
        let section = self.section as usize;
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.highlight(shown.get(at.saturating_sub(1))),
            KeyCode::Down | KeyCode::Char('j') => {
                self.highlight(shown.get((at + 1).min(shown.len().saturating_sub(1))));
            }
            KeyCode::Home => self.highlight(shown.first()),
            KeyCode::End => self.highlight(shown.last()),
            KeyCode::Right | KeyCode::Tab => self.open_section(Section::ALL[(section + 1) % 5]),
            KeyCode::Left | KeyCode::BackTab => self.open_section(Section::ALL[(section + 4) % 5]),
            KeyCode::Char(c @ '1'..='5') => {
                self.open_section(Section::ALL[c as usize - '1' as usize]);
            }
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Esc if !self.query.is_empty() => self.query.clear(),
            KeyCode::Esc | KeyCode::Char('q') => return Act::Leave,
            KeyCode::Enter => {
                if let Some(row) = shown.get(at) {
                    return Act::Change(row);
                }
            }
            _ => {}
        }
        Act::Nothing
    }

    fn key_in_list(&mut self, code: KeyCode) -> Act {
        let Some(open) = self.choosing.as_mut() else {
            return Act::Nothing;
        };
        let list = open.list.list();
        match code {
            KeyCode::Up | KeyCode::Char('k') => open.at = open.at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => open.at = (open.at + 1).min(list.len() - 1),
            KeyCode::Esc | KeyCode::Char('q') => self.choosing = None,
            KeyCode::Enter => {
                let picked = Act::Picked(open.list, list[open.at].0);
                self.choosing = None;
                return picked;
            }
            _ => {}
        }
        Act::Nothing
    }
}

/// The left column's width, and the window that has room for it.
const SIDE: u16 = 30;
const WIDE: u16 = 100;

/// The sections, the search field and the rows, in `area`.
pub fn draw(frame: &mut Frame, area: Rect, page: &Page, loaded: &Loaded) {
    let side = if area.width >= WIDE { SIDE } else { 0 };
    let top = if side == 0 { 1 } else { 0 };
    let body = Rect {
        x: area.x + side,
        y: area.y + top,
        width: area.width - side,
        height: area.height.saturating_sub(top),
    };
    if side > 0 {
        let column = Rect {
            width: side,
            ..area
        };
        frame.render_widget(
            Paragraph::new(side_lines(page, loaded, area.height)),
            column,
        );
    } else {
        let bar = Rect { height: 1, ..area };
        frame.render_widget(Paragraph::new(tab_line(page, loaded, area.width)), bar);
    }
    let title = match page.query.trim() {
        "" => page.section.name().to_string(),
        words => format!("Search: {words}"),
    };
    let block = widgets::panel(&title, LINE);
    let inner = block.inner(body);
    frame.render_widget(block, body);
    draw_rows(frame, inner, page, loaded);
    if let Some(open) = &page.choosing {
        draw_list(frame, area, open);
    }
}

fn search_span(page: &Page, room: usize) -> Vec<Span<'static>> {
    let key = widgets::keycap("/");
    if !page.typing && page.query.is_empty() {
        return vec![key, Span::styled(" search", fg(MUTED))];
    }
    // the end of a long search is the part being typed
    let words = tail(&page.query, room.max(6) - 2);
    let mut spans = vec![key, Span::styled(format!(" {words}"), fg(TEXT))];
    if page.typing {
        spans.push(Span::styled("▏", fg(AMBER)));
    }
    spans
}

fn side_lines(page: &Page, loaded: &Loaded, height: u16) -> Vec<Line<'static>> {
    let room = SIDE as usize - 2;
    let mut search = vec![Span::raw(" ")];
    search.extend(search_span(page, room - 5));
    let mut lines = vec![Line::from(search), Line::default()];
    // the status lines, then the gaps, go when the window is short
    let (statuses, gaps) = (height >= 12, height >= 17);
    for (i, section) in Section::ALL.into_iter().enumerate() {
        let status = &loaded.status[i];
        let here = section == page.section && page.query.trim().is_empty();
        let base = theme::row(here);
        let name = match here {
            true => base.fg(AMBER).add_modifier(Modifier::BOLD),
            false => base.fg(TEXT),
        };
        let dot = if status.amber { "●" } else { " " };
        let text = format!(" {}  {:<w$}", i + 1, section.name(), w = room - 6);
        lines.push(Line::from(vec![
            Span::styled(text, name),
            Span::styled(format!("{dot} "), base.fg(AMBER)),
        ]));
        if statuses {
            let color = if status.amber { AMBER } else { MUTED };
            let text = cut(&status.text, room - 5);
            lines.push(Line::from(Span::styled(
                pad(&format!("    {text}"), room),
                base.fg(color),
            )));
        }
        if gaps {
            lines.push(Line::default());
        }
    }
    lines
}

fn tab_line(page: &Page, loaded: &Loaded, width: u16) -> Line<'static> {
    let searching = page.typing || !page.query.is_empty();
    // names go before numbers do
    let names = width >= 74 && !searching || width >= 90;
    let mut spans = vec![Span::raw(" ")];
    for (i, section) in Section::ALL.into_iter().enumerate() {
        let here = section == page.section && page.query.trim().is_empty();
        let style = match (here, loaded.status[i].amber) {
            (true, _) => fg(AMBER).bg(CURSOR).add_modifier(Modifier::BOLD),
            (false, true) => fg(AMBER),
            (false, false) => fg(MUTED),
        };
        let dot = if loaded.status[i].amber { "●" } else { "" };
        let text = match names || section == page.section {
            true => format!(" {} {}{dot} ", i + 1, section.name()),
            false => format!(" {}{dot} ", i + 1),
        };
        spans.push(Span::styled(text, style));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::raw(" "));
    let used: usize = spans.iter().map(|s| s.width()).sum();
    spans.extend(search_span(page, (width as usize).saturating_sub(used + 5)));
    Line::from(spans)
}

fn action(row: &Row, value: &str) -> &'static str {
    match row.kind {
        Kind::Run(word) => word,
        Kind::Open => "open",
        Kind::Text | Kind::Clearable => "change",
        Kind::Flip if value.starts_with("on") => "turn off",
        Kind::Flip => "turn on",
        Kind::Pick => "pick",
        Kind::Show => "",
    }
}

fn draw_rows(frame: &mut Frame, area: Rect, page: &Page, loaded: &Loaded) {
    let shown = page.shown(&loaded.facts);
    if shown.is_empty() {
        let none = "Nothing here matches. Settings for other kinds of player are hidden.";
        let lines: Vec<Line> = wrap(none, area.width as usize)
            .into_iter()
            .map(|l| Line::from(Span::styled(l, fg(MUTED))))
            .collect();
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }
    let width = area.width as usize;
    let searching = !page.query.trim().is_empty();
    let at = page.at(&shown);
    let label_w = (width * 2 / 5).clamp(12, 32);
    let mut lines: Vec<Line> = Vec::new();
    let (mut from, mut to) = (0, 0);
    let mut last = None;
    for (i, row) in shown.iter().enumerate() {
        if last != Some((row.section, row.group)) {
            if last.is_some() {
                lines.push(Line::default());
            }
            let head = match searching {
                true => format!("{} › {}", row.section.name(), row.group),
                false => row.group.to_string(),
            };
            lines.push(Line::from(Span::styled(head, bold(GROUP))));
            last = Some((row.section, row.group));
        }
        let value = loaded.values.get(&row.id).map_or("", String::as_str);
        let here = i == at && !page.typing;
        if i == at {
            from = lines.len();
        }
        lines.extend(row_lines(row, value, here, label_w, width));
        if i == at {
            to = lines.len();
        }
    }
    // the highlighted row in the middle, or all of it if it only just fits
    let height = area.height as usize;
    let room = lines.len().saturating_sub(height);
    let middle = ((from + to) / 2).saturating_sub(height / 2);
    let mut top = middle.min(room);
    if to > top + height {
        top = to - height;
    }
    top = top.min(from);
    let view: Vec<Line> = lines.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(view), area);
}

/// A row, and under a highlighted one its help and what ⏎ does.
fn row_lines(
    row: &Row,
    value: &str,
    here: bool,
    label_w: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let base = theme::row(here);
    let value_w = width.saturating_sub(label_w + 3).max(4);
    let (shown, color) = match (row.kind, value) {
        (Kind::Flip, v) if v.starts_with("on") => (format!("● {v}"), GREEN),
        (Kind::Flip, v) => (format!("○ {v}"), MUTED),
        (_, "(empty)") => ("not set".to_string(), FAINT),
        (_, v) if v.contains("not encrypted") => (v.to_string(), AMBER),
        (_, v) => (v.to_string(), TEXT),
    };
    // all of a long value shows while its row is highlighted
    let values = match here {
        true => wrap(&shown, value_w),
        false => vec![cut(&shown, value_w)],
    };
    let mark = widgets::pointer(here);
    let label_style = match here {
        true => base.fg(AMBER).add_modifier(Modifier::BOLD),
        false => base.fg(MUTED),
    };
    let mut lines = Vec::new();
    for (i, v) in values.into_iter().enumerate() {
        let label = if i == 0 {
            cut(row.label, label_w)
        } else {
            String::new()
        };
        lines.push(Line::from(vec![
            Span::styled(if i == 0 { mark } else { "  " }, label_style),
            Span::styled(pad(&label, label_w + 1), label_style),
            Span::styled(pad(&v, value_w), base.fg(color)),
        ]));
    }
    if !here {
        return lines;
    }
    let act = match action(row, value) {
        "" => String::new(),
        word => format!("⏎ {word}"),
    };
    let help_w = width.saturating_sub(act.width() + 5).max(8);
    for (i, help) in wrap(row.help, help_w).into_iter().enumerate() {
        let act = if i == 0 { act.clone() } else { String::new() };
        let gap = width.saturating_sub(help_w + 3 + act.width());
        lines.push(Line::from(vec![
            Span::styled(format!("  {}", pad(&help, help_w)), base.fg(MUTED)),
            Span::styled(format!("{}{act} ", " ".repeat(gap)), base.fg(AMBER)),
        ]));
    }
    lines
}

fn draw_list(frame: &mut Frame, area: Rect, open: &Choosing) {
    let list = open.list.list();
    let name_w = list.iter().map(|c| c.1.width()).max().unwrap_or(0) + 3;
    let note_w = list.iter().map(|c| c.2.width()).max().unwrap_or(0);
    // the borders, a gap and the keys
    let size = ((name_w + note_w + 8).max(42) as u16, list.len() as u16 + 4);
    let inner = widgets::popup(frame, area, size, open.row.label, AMBER);
    let room = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    for (i, (_, name, note)) in list.iter().enumerate() {
        let here = i == open.at;
        let base = theme::row(here);
        let mark = widgets::pointer(here);
        let color = if here { AMBER } else { TEXT };
        let name = pad(&format!("{mark}{name}"), name_w + 2);
        let left = room.saturating_sub(name.width());
        lines.push(Line::from(vec![
            Span::styled(name, base.fg(color)),
            Span::styled(pad(note, left), base.fg(MUTED)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
    let keys = [("⏎", "choose"), ("esc", "keep it as it is")];
    widgets::popup_keys(frame, inner, &keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: Facts = Facts {
        ipod: false,
        zune: false,
        zune_hd: false,
        card_slot: true,
        paired: false,
        early_ipod: false,
        old_credentials: false,
        update: false,
        replaced: false,
    };
    const IPOD: Facts = Facts {
        ipod: true,
        card_slot: false,
        ..CARD
    };
    const HD: Facts = Facts {
        zune: true,
        zune_hd: true,
        card_slot: false,
        ..CARD
    };

    fn ids(page: &Page, facts: &Facts) -> Vec<SettingId> {
        page.shown(facts).iter().map(|r| r.id).collect()
    }

    fn typed(page: &mut Page, words: &str, facts: &Facts) {
        page.key(KeyCode::Char('/'), facts);
        for c in words.chars() {
            page.key(KeyCode::Char(c), facts);
        }
    }

    #[test]
    fn every_row_is_there_once_with_its_words() {
        let mut seen = std::collections::HashSet::new();
        for row in ROWS {
            assert!(seen.insert(row.id), "{:?} twice", row.id);
            assert!(!row.help.is_empty() && !row.label.is_empty());
            // ⏎ does what the name says it does
            let fits = match row.id {
                SettingId::Typed(_) => matches!(row.kind, Kind::Text | Kind::Clearable),
                SettingId::Choice(_) => row.kind == Kind::Pick,
                SettingId::Switch(_) => row.kind == Kind::Flip,
                SettingId::Job(_) => matches!(row.kind, Kind::Run(_) | Kind::Open),
                SettingId::Info(_) => row.kind == Kind::Show,
            };
            assert!(fits, "{:?}", row.id);
            for hint in ["⏎", "(", "- clears"] {
                assert!(!row.label.contains(hint), "{}", row.label);
            }
        }
        // a group's rows are together, or its heading would show twice
        let mut groups: Vec<_> = ROWS.iter().map(|r| (r.section as u8, r.group)).collect();
        groups.dedup();
        let all = groups.len();
        groups.sort();
        groups.dedup();
        assert_eq!(all, groups.len());
    }

    #[test]
    fn rows_for_other_players_are_hidden() {
        let mut page = Page::default();
        page.go_to(SettingId::Typed(PromptKind::Name));
        let (walkman, ipod, hd) = (ids(&page, &CARD), ids(&page, &IPOD), ids(&page, &HD));
        assert!(
            walkman.contains(&SettingId::Typed(PromptKind::Sd))
                && !walkman.contains(&SettingId::Typed(PromptKind::ZuneKeys))
        );
        assert!(
            !walkman.contains(&SettingId::Job(Job::Podcasts))
                && !walkman.contains(&SettingId::Choice(Choice::IpodFirmware))
        );
        assert!(
            ipod.contains(&SettingId::Choice(Choice::IpodFirmware))
                && !ipod.contains(&SettingId::Choice(Choice::Destination))
        );
        assert!(
            hd.contains(&SettingId::Typed(PromptKind::ZuneKeys))
                && hd.contains(&SettingId::Job(Job::Podcasts))
                && !hd.contains(&SettingId::Typed(PromptKind::SdMax))
        );
        page.go_to(SettingId::Switch(Switch::Sync(SyncStep::Likes)));
        assert!(
            ids(&page, &HD).contains(&SettingId::Switch(Switch::Sync(SyncStep::ArtistPictures)))
        );
        let classic = Facts {
            zune_hd: false,
            ..HD
        };
        assert!(!ids(&page, &classic)
            .contains(&SettingId::Switch(Switch::Sync(SyncStep::ArtistPictures))));
        assert!(
            ids(&page, &classic).contains(&SettingId::Switch(Switch::Sync(SyncStep::PodcastFeeds)))
        );
    }

    #[test]
    fn search_finds_rows_by_their_help_and_esc_clears_it_first() {
        let mut page = Page::default();
        page.go_to(SettingId::Typed(PromptKind::Workers));
        // only the help says this
        typed(&mut page, "openSUBSONIC", &CARD);
        assert_eq!(
            ids(&page, &CARD),
            [SettingId::Typed(PromptKind::Account(Account::NavidromeUrl))]
        );
        // digits and letters are typed, not keys
        assert!(page.typing && page.section() == Section::Sync);
        page.key(KeyCode::Enter, &CARD);
        assert!(
            matches!(page.key(KeyCode::Enter, &CARD), Act::Change(r) if r.id == SettingId::Typed(PromptKind::Account(Account::NavidromeUrl)))
        );
        assert!(matches!(page.key(KeyCode::Esc, &CARD), Act::Nothing));
        assert_eq!(page.section(), Section::Sync);
        assert!(matches!(page.key(KeyCode::Esc, &CARD), Act::Leave));
        // rows for other players stay hidden
        typed(&mut page, "lossless", &CARD);
        assert!(ids(&page, &CARD).is_empty());
        page.key(KeyCode::Down, &CARD);
        assert!(matches!(page.key(KeyCode::Enter, &CARD), Act::Nothing));
        page.key(KeyCode::Esc, &CARD);
        typed(&mut page, "accounts token", &CARD);
        assert!(
            ids(&page, &CARD).starts_with(&[SettingId::Typed(PromptKind::Account(
                Account::ListenBrainzToken
            ))])
        );
    }

    #[test]
    fn each_section_keeps_its_row_even_as_others_go() {
        let mut page = Page::default();
        page.key(KeyCode::Char('2'), &IPOD);
        for _ in 0..3 {
            page.key(KeyCode::Down, &IPOD);
        }
        assert!(
            matches!(page.key(KeyCode::Enter, &IPOD), Act::Change(r) if r.id == SettingId::Choice(Choice::IpodFirmware))
        );
        page.key(KeyCode::Down, &IPOD);
        page.key(KeyCode::Right, &IPOD);
        assert_eq!(page.section(), Section::Accounts);
        page.key(KeyCode::Left, &IPOD);
        // the same row, though it is at another place for this player
        assert!(
            matches!(page.key(KeyCode::Enter, &CARD), Act::Change(r) if r.id == SettingId::Job(Job::ChooseMusic))
        );
        page.key(KeyCode::Char('1'), &CARD);
        page.key(KeyCode::Left, &CARD);
        assert_eq!(page.section(), Section::About, "round the end");
    }

    #[test]
    fn a_list_starts_at_what_is_saved() {
        let mut page = Page::default();
        let row = ROWS
            .iter()
            .find(|r| r.id == SettingId::Choice(Choice::Destination))
            .unwrap();
        page.choose(row, "internal");
        page.key(KeyCode::Down, &CARD);
        assert!(matches!(
            page.key(KeyCode::Enter, &CARD),
            Act::Picked(Choice::Destination, "sd")
        ));
        page.choose(row, "internal");
        assert!(matches!(page.key(KeyCode::Esc, &CARD), Act::Nothing));
        assert!(page.choosing.is_none());
    }

    fn text(page: &Page, loaded: &Loaded, w: u16, h: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(w, h);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, f.area(), page, loaded)).unwrap();
        let cells = &terminal.backend().buffer().content;
        cells
            .chunks(w as usize)
            .map(|line| line.iter().map(|c| c.symbol()).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn every_row_can_be_seen_at_any_size() {
        let mut loaded = Loaded {
            facts: HD,
            ..Loaded::default()
        };
        loaded.facts.old_credentials = true;
        loaded.facts.update = true;
        loaded.facts.replaced = true;
        loaded.status[0].text = "4210 tracks".into();
        let long = "/Volumes/名前 with a long name/that goes on/and on/and on/to its very END";
        loaded
            .values
            .insert(SettingId::Typed(PromptKind::MusicFolder), long.into());
        for (w, h) in [(140, 40), (100, 16), (99, 24), (80, 20), (60, 10), (40, 12)] {
            for row in ROWS.iter().filter(|r| r.applies(&loaded.facts)) {
                let mut page = Page::default();
                page.go_to(row.id);
                let body = text(&page, &loaded, w, h);
                let start: String = row.label.chars().take(9).collect();
                assert!(
                    body.contains(&format!("▸ {start}")),
                    "{w}x{h} {:?}\n{body}",
                    row.id
                );
                let help = row.help.split(' ').next().unwrap();
                assert!(body.contains(help), "{w}x{h} {:?}\n{body}", row.id);
                page.choose(row, "");
                if row.kind == Kind::Pick {
                    text(&page, &loaded, w, h);
                }
            }
            let body = text(&Page::default(), &loaded, w, h);
            assert!(
                body.contains("END"),
                "a highlighted value shows whole\n{body}"
            );
            assert_eq!(body.contains("4210 tracks"), w >= WIDE, "{body}");
            assert!(body.contains("search") && body.contains("1"), "{body}");
        }
        text(&Page::default(), &loaded, 8, 3);
    }
}
