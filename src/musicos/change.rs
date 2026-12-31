//! What changes a player besides an upload: a sync session around the changes,
//! files to the trash, files under another name, and the look for new songs.
//!
//! As `upload`, this does not ask whether the app may write there. That is
//! asked with a `storage::target::Target`, which `player` is called through.

use serde_json::{json, Value};

use super::client::{self, answer, in_url, text, Client, Kind, Result, Storage, Trouble};

/// Shown on the player's web page while the session is open.
const LABEL: &str = "media-ferry";

/// What a session will upload, for the player's own screen. It cannot be told
/// later, and a close estimate is good enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub bytes: u64,
}

/// Opens a sync session: until it ends, the player does not look for new songs
/// after each file. It has one session at a time, and ends one by itself after
/// 5 minutes in which no change began or ended.
pub(super) fn begin(player: &Client, storage: Storage, totals: Option<Totals>) -> Result<String> {
    let path = "/api/v1/sync/begin";
    let mut ask = json!({ "root": storage.name(), "label": LABEL });
    // an older musicOS takes no notice of them
    if let Some(totals) = totals {
        ask["total_files"] = json!(totals.files);
        ask["total_bytes"] = json!(totals.bytes);
    }
    let begun = client::json(answer(path, player.request("POST", path).send_json(ask))?)?;
    text(&begun, "sync_id")
}

/// The session this app opened, if one is open. Another computer's has the same
/// label, but the player lets nobody else [`cancel`] it.
pub(super) fn ours(player: &Client) -> Result<Option<String>> {
    let path = "/api/v1/sync/status";
    let said = client::json(answer(path, player.request("GET", path).call())?)?;
    let open = &said["active_session"];
    let ours = open["label"] == LABEL;
    Ok(open["sync_id"].as_str().filter(|_| ours).map(String::from))
}

/// Ends a session. Gives whether the player says that it looks for the songs now.
pub(super) fn commit(player: &Client, id: &str) -> Result<bool> {
    let path = format!("/api/v1/sync/{id}/commit");
    // no body: the service leaves one unread, and the answer gets lost
    let done = client::json(answer(&path, player.slow_request("POST", &path).call())?)?;
    // `scan_triggered` is true for a look that was refused, too
    let started = &done["scan"]["started"];
    Ok(started == true || started.as_u64().is_some_and(|n| n > 0))
}

/// Ends a session that did not get to its end, or in which nothing was changed:
/// the player does not call it finished. It looks for new songs by itself if a
/// file was changed.
pub(super) fn cancel(player: &Client, id: &str) -> Result<()> {
    let path = format!("/api/v1/sync/{id}");
    // the look is asked for before it answers
    answer(&path, player.slow_request("DELETE", &path).call())?;
    Ok(())
}

/// The player keeps some room free, and then not even lets go of a file.
fn stuck(t: Trouble) -> Trouble {
    match t.kind {
        Kind::Full => Trouble::new(
            Kind::Stuck,
            "it is so full that the Walkman lets nothing be removed or moved over Wi-Fi. Empty its trash, or remove some files by cable, and try again",
        ),
        _ => t,
    }
}

/// Moves a file to the trash of its storage, where it still takes space.
pub(super) fn trash(
    player: &Client,
    storage: Storage,
    rel: &str,
    session: Option<&str>,
) -> Result<()> {
    let mut path = format!("/api/v1/files{}", in_url(&storage.path(rel)?));
    if let Some(id) = session {
        path += &format!("?sync_id={id}");
    }
    answer(&path, player.request("DELETE", &path).call()).map_err(stuck)?;
    Ok(())
}

/// Gives a file or a folder another name on the same storage, making the folder it goes to.
/// A file that has the name already stays, and this fails, unless it is to be
/// replaced.
pub(super) fn rename(
    player: &Client,
    storage: Storage,
    from: &str,
    to: &str,
    replace: bool,
    session: Option<&str>,
) -> Result<()> {
    let path = "/api/v1/files/move";
    let (from, to) = (storage.path(from)?, storage.path(to)?);
    let mut ask = json!({ "from": from, "to": to, "overwrite": replace });
    if let Some(id) = session {
        ask["sync_id"] = json!(id);
    }
    answer(path, player.request("POST", path).send_json(ask)).map_err(stuck)?;
    Ok(())
}

/// How the player's look for new songs is doing, or how the last one went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Look {
    pub running: bool,
    pub done: u64,
    pub total: u64,
    /// The songs its library shows.
    pub songs: u64,
}

pub(super) fn look(player: &Client) -> Result<Look> {
    let path = "/api/v1/jobs/library-scan";
    let said = client::json(answer(path, player.request("GET", path).call())?)?;
    let count = |field: &str| said[field].as_u64().unwrap_or(0);
    Ok(Look {
        running: text(&said, "status")? == "running",
        done: count("done"),
        total: count("total"),
        songs: count("tracks"),
    })
}

/// Asks it to look for new songs. It may refuse, or agree and not do it.
pub(super) fn ask_to_look(player: &Client) -> Result<()> {
    let path = "/api/v1/library/scan";
    let said: Result<Value> =
        answer(path, player.slow_request("POST", path).call()).and_then(client::json);
    said.map(|_| ())
}

/// Whether an error says that the storage, the token or the player is gone, so
/// that nothing after it can work either.
pub(super) fn ends_all(kind: Kind) -> bool {
    match kind {
        Kind::Away
        | Kind::SignedOut
        | Kind::Forbidden
        | Kind::OtherPlayer
        | Kind::Gone
        | Kind::Stuck
        | Kind::Stopped => true,
        Kind::NotFound
        | Kind::Conflict
        | Kind::Duplicate
        | Kind::NoSession
        | Kind::Full
        | Kind::Other => false,
    }
}
