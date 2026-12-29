//! The kinds of player there are.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Decides how music, playlists and likes are written. Saved in `sync.json`
/// by name: a new name for a kind would lose every player saved as one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlayerKind {
    /// A Walkman with Cinder; also one saved before kinds were.
    #[default]
    #[serde(rename = "cinder")]
    Cinder,
    #[serde(rename = "android-walkman")]
    Android,
    /// A Walkman with Sony's own system.
    #[serde(rename = "stock")]
    Stock,
    /// An iPod (Rockbox dual-boot) whose Apple side reads an iTunesDB.
    #[serde(rename = "ipod")]
    Ipod,
    /// A Microsoft Zune (HD or classic), reached over USB as `zune://<serial>`.
    #[serde(rename = "zune")]
    Zune,
}

impl PlayerKind {
    /// A Walkman, whichever software it has.
    pub fn is_walkman(self) -> bool {
        match self {
            PlayerKind::Cinder | PlayerKind::Android | PlayerKind::Stock => true,
            PlayerKind::Ipod | PlayerKind::Zune => false,
        }
    }

    pub const ALL: [PlayerKind; 5] = [
        PlayerKind::Cinder,
        PlayerKind::Android,
        PlayerKind::Stock,
        PlayerKind::Ipod,
        PlayerKind::Zune,
    ];

    /// As saved in `sync.json`.
    pub const fn name(self) -> &'static str {
        match self {
            PlayerKind::Cinder => "cinder",
            PlayerKind::Android => "android-walkman",
            PlayerKind::Stock => "stock",
            PlayerKind::Ipod => "ipod",
            PlayerKind::Zune => "zune",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// One volume and no card slot: music always goes to the player.
    pub fn single_volume(self) -> bool {
        match self {
            PlayerKind::Ipod | PlayerKind::Zune => true,
            PlayerKind::Cinder | PlayerKind::Android | PlayerKind::Stock => false,
        }
    }
}

impl fmt::Display for PlayerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.3.1 and older read and write these names.
    #[test]
    fn kinds_are_saved_under_the_names_they_always_had() {
        let names = ["cinder", "android-walkman", "stock", "ipod", "zune"];
        assert_eq!(PlayerKind::ALL.map(PlayerKind::name), names);
        for kind in PlayerKind::ALL {
            let saved = serde_json::to_value(kind).unwrap();
            assert_eq!(saved, kind.name());
            assert_eq!(serde_json::from_value::<PlayerKind>(saved).unwrap(), kind);
            assert_eq!(PlayerKind::from_name(kind.name()), Some(kind));
        }
        for other in ["", "Cinder", "walkman"] {
            assert_eq!(PlayerKind::from_name(other), None);
            assert!(serde_json::from_value::<PlayerKind>(other.into()).is_err());
        }
    }
}
