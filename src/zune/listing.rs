//! The Zune's track list, kept between reads.
//!
//! Reading every tag of every track takes a Zune many seconds, and a sync
//! needs the list several times over. The first read of a plugged-in Zune is a
//! full one ([`Session::music_tracks`]). Later ones ([`Session::tracks`]) ask
//! only for what can change by itself, plays and ratings. That reply also names
//! every track there is, so only those new on the Zune are read in full. When a
//! track Media Ferry did not delete is missing from it, everything is read again.
//!
//! The list is dropped when the Zune is unplugged, and a track Media Ferry
//! creates, deletes or edits is forgotten, so it is read again.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::device::{self, AnyValue, Session, ZuneError};
use super::track::{track_from_props, DeviceTrack, MUSIC_FORMATS, RATING, USE_COUNT};

pub(super) const EVERY_OBJECT: u32 = 0xFFFF_FFFF;
const EVERY_PROP: u32 = 0xFFFF_FFFF;
/// More new tracks than this are read with a full listing, not one by one.
const MAX_SINGLE_READS: usize = 200;

struct Kept {
    /// The USB connection the list was read over (`Session::connection`).
    connection: String,
    tracks: HashMap<u32, DeviceTrack>,
}

/// Serial -> its tracks.
static KEPT: Mutex<Option<HashMap<String, Kept>>> = Mutex::new(None);

fn with_kept<R>(f: impl FnOnce(&mut HashMap<String, Kept>) -> R) -> R {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    f(kept.get_or_insert_with(HashMap::new))
}

/// Drops the lists of Zunes not in `plugged` (serials).
pub(super) fn keep_only(plugged: &[String]) {
    with_kept(|k| k.retain(|serial, _| plugged.contains(serial)));
}

/// Forgets one object, which is about to be changed or was just made. A no-op
/// for objects that are not tracks.
pub(super) fn forget(serial: &str, handle: u32) {
    with_kept(|k| {
        if let Some(k) = k.get_mut(serial) {
            k.tracks.remove(&handle);
        }
    });
}

/// GetObjectPropList, as reading the tracks needs it.
pub(super) trait Props {
    fn props(
        &mut self,
        handle: u32,
        format: u16,
        code: u32,
    ) -> Result<HashMap<u32, HashMap<u16, AnyValue>>, ZuneError>;
}

impl Props for Session {
    fn props(
        &mut self,
        handle: u32,
        format: u16,
        code: u32,
    ) -> Result<HashMap<u32, HashMap<u16, AnyValue>>, ZuneError> {
        let raw = self.prop_list_of(handle, format, code, 0)?;
        device::parse_prop_list(&raw)
            .ok_or_else(|| ZuneError::Protocol("ObjectPropList was cut short".into()))
    }
}

/// `known` brought up to date with the device: new plays and ratings, and the
/// new tracks read in full. None when a full listing is called for: too many
/// new tracks, or a track missing from either reply (it is gone, or this Zune
/// does not report that counter for it, which looks the same).
fn refresh<P: Props>(
    dev: &mut P,
    known: &HashMap<u32, DeviceTrack>,
) -> Result<Option<Vec<DeviceTrack>>, ZuneError> {
    let mut out = Vec::with_capacity(known.len());
    let mut new = Vec::new();
    let mut seen = 0;
    for (format, _) in MUSIC_FORMATS {
        let plays = dev.props(EVERY_OBJECT, format, USE_COUNT as u32)?;
        if plays.is_empty() {
            continue; // no tracks of this format
        }
        let ratings = dev.props(EVERY_OBJECT, format, RATING as u32)?;
        let counted: HashSet<u32> = plays.keys().copied().collect();
        if counted != ratings.keys().copied().collect() {
            return Ok(None);
        }
        for (handle, mut now) in plays {
            now.extend(ratings.get(&handle).cloned().unwrap_or_default());
            match known.get(&handle).filter(|t| t.format == format) {
                Some(t) => {
                    seen += 1;
                    let counters = track_from_props(handle, format, &now);
                    out.push(DeviceTrack {
                        plays: counters.plays,
                        rating: counters.rating,
                        ..t.clone()
                    });
                }
                None => new.push((handle, format)),
            }
        }
    }
    if seen < known.len() || new.len() > MAX_SINGLE_READS {
        return Ok(None);
    }
    for (handle, format) in new {
        let mut got = dev.props(handle, 0, EVERY_PROP)?;
        let Some(p) = got.remove(&handle) else {
            return Ok(None);
        };
        out.push(track_from_props(handle, format, &p));
    }
    out.sort_by_key(|t| t.handle);
    Ok(Some(out))
}

impl Session {
    /// Every music track on the Zune, as [`Session::music_tracks`] lists them,
    /// but quickly when they were listed before over this USB connection.
    pub fn tracks(
        &mut self,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Vec<DeviceTrack>, ZuneError> {
        let serial = self.found.serial.clone();
        let known = with_kept(|k| {
            k.get(&serial)
                .filter(|k| k.connection == self.connection && !k.tracks.is_empty())
                .map(|k| k.tracks.clone())
        });
        let mut tracks = None;
        if let Some(known) = known {
            progress("checking for changes");
            let mut span = crate::trace::span("zune.track_changes");
            // a failed check is not trusted: the full listing says what's wrong
            tracks = refresh(self, &known).unwrap_or(None);
            span.rows(tracks.as_ref().map_or(0, Vec::len));
        }
        let tracks = match tracks {
            Some(t) => t,
            None => {
                with_kept(|k| k.remove(&serial));
                self.music_tracks(progress)?
            }
        };
        with_kept(|k| {
            k.insert(
                serial,
                Kept {
                    connection: self.connection.clone(),
                    tracks: tracks.iter().map(|t| (t.handle, t.clone())).collect(),
                },
            )
        });
        Ok(tracks)
    }
}

#[cfg(test)]
mod tests {
    use super::super::objects::zprop;
    use super::super::track::{classic_tracks, prop, read_all, CLASSIC_FIXTURE};
    use super::*;

    /// The recorded Zune, answering property lists and counting single reads.
    struct Replay {
        objects: HashMap<u32, HashMap<u16, AnyValue>>,
        singles: Vec<u32>,
        /// Properties asked of every track at once.
        of_all: HashSet<u32>,
    }

    impl Replay {
        fn new() -> Self {
            Replay {
                objects: device::parse_prop_list(CLASSIC_FIXTURE).unwrap(),
                singles: Vec::new(),
                of_all: HashSet::new(),
            }
        }
        fn set(&mut self, handle: u32, code: u16, v: i64) {
            let p = self.objects.get_mut(&handle).unwrap();
            p.insert(code, AnyValue::Int(v as _));
        }
    }

    impl Props for Replay {
        fn props(
            &mut self,
            handle: u32,
            format: u16,
            code: u32,
        ) -> Result<HashMap<u32, HashMap<u16, AnyValue>>, ZuneError> {
            if handle != EVERY_OBJECT {
                self.singles.push(handle);
            } else {
                self.of_all.insert(code);
            }
            let is = |p: &HashMap<u16, AnyValue>| matches!(p.get(&zprop::OBJECT_FORMAT), Some(AnyValue::Int(f)) if *f as u16 == format);
            Ok(self
                .objects
                .iter()
                .filter(|(h, p)| {
                    (handle == EVERY_OBJECT || **h == handle) && (format == 0 || is(p))
                })
                .map(|(h, p)| {
                    let mut p = p.clone();
                    p.retain(|c, _| code == EVERY_PROP || *c as u32 == code);
                    (*h, p)
                })
                .filter(|(_, p)| !p.is_empty())
                .collect())
        }
    }

    fn known() -> HashMap<u32, DeviceTrack> {
        classic_tracks()
            .into_iter()
            .map(|t| (t.handle, t))
            .collect()
    }

    #[test]
    fn a_full_listing_asks_each_track_for_its_size() {
        let mut dev = Replay::new();
        let got = read_all(&mut dev, &mut |_| {}).unwrap();
        assert_eq!(got, classic_tracks());
        assert!(got.iter().all(|t| t.size > 0));
        // all at once takes a slow Zune longer than the read waits
        assert!(!dev.of_all.contains(&(prop::OBJECT_SIZE as u32)));
        assert!(!dev.of_all.contains(&EVERY_PROP));
        assert_eq!(dev.singles.len(), got.len());
    }

    #[test]
    fn an_unchanged_zune_gives_the_same_list_without_reading_tags() {
        let mut dev = Replay::new();
        assert_eq!(
            refresh(&mut dev, &known()).unwrap().unwrap(),
            classic_tracks()
        );
        assert!(dev.singles.is_empty());
    }

    #[test]
    fn plays_and_hearts_made_since_are_picked_up() {
        let mut dev = Replay::new();
        dev.set(0x0100_010d, USE_COUNT, 7);
        dev.set(0x0100_010d, RATING, 8);
        let got = refresh(&mut dev, &known()).unwrap().unwrap();
        let t = got.iter().find(|t| t.handle == 0x0100_010d).unwrap();
        assert_eq!((t.plays, t.rating, t.track_no), (7, 8, 9));
    }

    #[test]
    fn only_new_tracks_are_read_in_full() {
        let mut dev = Replay::new();
        let mut before = known();
        before.remove(&0x0100_010e); // sent since
        let got = refresh(&mut dev, &before).unwrap().unwrap();
        assert_eq!(got, classic_tracks());
        assert_eq!(dev.singles, [0x0100_010e]);
    }

    #[test]
    fn a_track_missing_from_a_reply_calls_for_a_full_listing() {
        let mut dev = Replay::new();
        dev.objects.get_mut(&0x0100_010d).unwrap().remove(&RATING);
        assert!(refresh(&mut dev, &known()).unwrap().is_none());
        dev.objects
            .get_mut(&0x0100_010d)
            .unwrap()
            .remove(&USE_COUNT);
        assert!(refresh(&mut dev, &known()).unwrap().is_none());
        dev.objects.remove(&0x0100_010d);
        assert!(refresh(&mut dev, &known()).unwrap().is_none());
    }

    #[test]
    fn unplugging_drops_the_list_and_writes_forget_the_track() {
        let put = |serial: &str| {
            with_kept(|k| {
                k.insert(
                    serial.into(),
                    Kept {
                        connection: "1".into(),
                        tracks: known(),
                    },
                )
            })
        };
        put("t-forget");
        forget("t-forget", 0x0100_010d);
        // None when another test listed the bus in between
        let left = with_kept(|k| k.get("t-forget").map(|k| k.tracks.len()));
        assert!(matches!(left, None | Some(9)), "{left:?}");
        put("t-gone");
        keep_only(&["another".into()]);
        assert!(with_kept(|k| !k.contains_key("t-gone")));
    }
}
