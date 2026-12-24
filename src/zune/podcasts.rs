//! Podcast episodes on a Zune: which are there, and taking one off. Putting
//! one on is [`Writer::push_episode`].
//!
//! An episode is told from others by its handle and its address together: the
//! Zune can give a handle again, and other software puts episodes there too.

use std::collections::HashMap;

use super::device::{AnyValue, ZuneError};
use super::objects::{format, long_text, zprop, Link, Writer};
use super::track::USE_COUNT;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OnZune {
    pub handle: u32,
    pub show: String,
    pub title: String,
    /// Where its file came from.
    pub url: String,
    /// Times heard to the end.
    pub plays: u32,
    /// Milliseconds in it was left at.
    pub place_ms: u32,
}

/// Every episode on the Zune. Reads only.
pub fn list<L: Link>(link: &mut L) -> Result<Vec<OnZune>, ZuneError> {
    let number = |v: &AnyValue| match v {
        AnyValue::Int(n) => u32::try_from(*n).unwrap_or(0),
        _ => 0,
    };
    let mut out = Vec::new();
    // names are for matching only, and some Zunes may not list shows
    let shows: HashMap<u32, String> = link
        .values(format::SHOW, zprop::NAME)
        .unwrap_or_default()
        .iter()
        .map(|(h, v)| (*h, long_text(v)))
        .collect();
    for f in [format::MP3, format::WMA, format::M4A] {
        let mut episodes: HashMap<u32, OnZune> = link
            .values(f, zprop::SHOW_REF)?
            .iter()
            .filter(|(_, v)| number(v) != 0)
            .map(|(h, v)| {
                let episode = OnZune {
                    handle: *h,
                    show: shows.get(&number(v)).cloned().unwrap_or_default(),
                    ..OnZune::default()
                };
                (*h, episode)
            })
            .collect();
        if episodes.is_empty() {
            continue;
        }
        for code in [zprop::NAME, zprop::SOURCE_URL, USE_COUNT, zprop::PLACE] {
            for (h, v) in link.values(f, code)? {
                let Some(e) = episodes.get_mut(&h) else {
                    continue;
                };
                match code {
                    zprop::NAME => e.title = long_text(&v),
                    zprop::SOURCE_URL => e.url = long_text(&v),
                    USE_COUNT => e.plays = number(&v),
                    _ => e.place_ms = number(&v),
                }
            }
        }
        out.extend(episodes.into_values());
    }
    out.sort_by_key(|e| e.handle);
    Ok(out)
}

impl<L: Link> Writer<'_, L> {
    /// Deletes an episode, and its podcast's folder once that is empty. The
    /// Zune removes the podcast itself when no episode is left.
    pub fn remove_episode(&mut self, handle: u32) -> Result<(), ZuneError> {
        let folder = self.parent_of(handle);
        self.remove_object(handle)?;
        if let Some(folder) = folder {
            self.tidy_podcast_folder(folder);
        }
        Ok(())
    }
}
