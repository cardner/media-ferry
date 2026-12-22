//! Where tokens, keys and passwords are kept: the credentials file, the
//! system's keychain, or 1Password. `credentials.json` holds the [`Place`]
//! (which store, and which secrets are in it), never a secret that is in
//! another store.
//!
//! A store is read when a secret is first needed, in a background task, and
//! its secrets then stay in memory until the app closes. One that cannot be
//! read is said to be so ([`Trouble`]); it never looks empty.
//!
//! * **Keychain** — one entry, `Media Ferry`: macOS Keychain, Windows
//!   Credential Manager, or Linux's Secret Service through `secret-tool`.
//! * **1Password** — its `op` tool, which asks the user in the 1Password app.
//!   Secrets are in an item this app made, or in items the user points at
//!   with an `op://` reference; those are only read. Secrets go to `op` on
//!   its standard input, never as arguments, which other programs can see.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Secrets by field name (`listenbrainz_token`, …).
pub type Secrets = BTreeMap<String, String>;

const ENTRY: &str = "Media Ferry";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Store {
    /// The credentials file itself.
    #[default]
    File,
    Keychain,
    OnePassword,
}

impl Store {
    pub fn name(self) -> &'static str {
        match self {
            Store::File => "the credentials file",
            Store::Keychain if cfg!(target_os = "macos") => "macOS Keychain",
            Store::Keychain if cfg!(windows) => "Windows Credential Manager",
            Store::Keychain => "the system keyring",
            Store::OnePassword => "1Password",
        }
    }
}

/// Which store, and what is in it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    #[serde(default)]
    pub store: Store,
    /// The secrets kept there. For 1Password, with the reference of each.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub held: BTreeMap<String, String>,
    /// 1Password: the account, when there are several.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
    /// 1Password: the vault, and in it the item this app made.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vault: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub item: String,
}

impl Place {
    pub fn is_file(&self) -> bool {
        self.store == Store::File
    }

    /// 1Password: the user's own item this secret is read from.
    pub fn points_to(&self, field: &str) -> Option<&str> {
        let reference = self.held.get(field)?;
        (!reference.is_empty() && !self.owns(field)).then_some(reference)
    }

    /// 1Password: is this secret in the item the app made?
    fn owns(&self, field: &str) -> bool {
        let item = format!("op://{}/{}/", self.vault, self.item);
        !self.item.is_empty() && self.held.get(field).is_some_and(|r| r.starts_with(&item))
    }
}

/// Why a secret cannot be had now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The store was read, and what was kept there is no longer in it.
    Gone(String),
    /// Locked, refused, or out of reach: it may well be there.
    Closed(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trouble::Gone(why) | Trouble::Closed(why) => f.write_str(why),
        }
    }
}

fn closed(why: impl Into<String>) -> Trouble {
    Trouble::Closed(why.into())
}

pub trait Vault {
    /// What `place` holds. A secret that is no longer there is left out.
    fn read(&self, place: &Place) -> Result<Secrets, Trouble>;
    /// Saves these secrets beside the others (an empty value clears one), and
    /// notes in `place` what it holds. For a new place, starts afresh.
    fn put(&self, place: &mut Place, changes: &Secrets) -> Result<(), Trouble>;
    /// Removes everything the app made there.
    fn discard(&self, place: &Place) -> Result<(), Trouble>;
}

/// Opens the store of `place`.
pub fn vault(store: Store) -> Result<Box<dyn Vault>, Trouble> {
    #[cfg(test)]
    {
        tests::stand_in(store)
    }
    #[cfg(not(test))]
    {
        // tests, and anyone keeping accounts apart, never touch the real ones
        if std::env::var("SONY_SYNC_CREDENTIALS").is_ok_and(|v| !v.trim().is_empty()) {
            return Err(closed(
                "SONY_SYNC_CREDENTIALS is set, and always means a file",
            ));
        }
        match store {
            Store::File => Err(closed("the credentials file is not a vault")),
            Store::Keychain => Ok(Box::new(Keychain)),
            Store::OnePassword => Ok(Box::new(OnePassword {
                op: find_op().ok_or_else(|| {
                    closed("1Password's command-line tool, op, is not installed (see 1password.dev/cli)")
                })?,
                time: OP_TIME,
            })),
        }
    }
}

// ── what was read, kept for this run ───────────────────────────

type Opened = Option<(Place, Result<Secrets, Trouble>)>;

#[cfg(not(test))]
fn with_opened<T>(f: impl FnOnce(&mut Opened) -> T) -> T {
    static OPENED: std::sync::Mutex<Opened> = std::sync::Mutex::new(None);
    // held while a store is read, so two tasks do not both ask the user
    f(&mut OPENED.lock().unwrap_or_else(|e| e.into_inner()))
}

#[cfg(test)]
fn with_opened<T>(f: impl FnOnce(&mut Opened) -> T) -> T {
    thread_local! { static OPENED: std::cell::RefCell<Opened> = const { std::cell::RefCell::new(None) } }
    OPENED.with(|o| f(&mut o.borrow_mut()))
}

#[cfg(not(test))]
fn with_asking<T>(f: impl FnOnce(&AtomicU8) -> T) -> T {
    static ASKING: AtomicU8 = AtomicU8::new(0);
    f(&ASKING)
}

/// Tests run side by side: each thread has its own.
#[cfg(test)]
fn with_asking<T>(f: impl FnOnce(&AtomicU8) -> T) -> T {
    thread_local! { static ASKING: AtomicU8 = const { AtomicU8::new(0) } }
    ASKING.with(f)
}

/// The store being read or written now. It may be asking the user.
pub fn asking() -> Option<Store> {
    match with_asking(|a| a.load(Ordering::Relaxed)) {
        1 => Some(Store::Keychain),
        2 => Some(Store::OnePassword),
        _ => None,
    }
}

/// Runs `f`, with `store` as the one [`asking`].
fn ask<T>(store: Store, f: impl FnOnce() -> T) -> T {
    with_asking(|a| a.store(store as u8, Ordering::Relaxed));
    let out = f();
    with_asking(|a| a.store(0, Ordering::Relaxed));
    out
}

/// Another thread holds what was read until the user answers.
fn busy() -> bool {
    !cfg!(test) && asking().is_some()
}

/// One secret of `place`, reading the store the first time. It may wait for
/// the user, so never call it from the thread that draws.
pub fn secret(place: &Place, field: &str) -> Result<String, Trouble> {
    if !place.held.contains_key(field) {
        return Ok(String::new());
    }
    with_opened(|opened| {
        if opened.as_ref().is_none_or(|(of, _)| of != place) {
            let got = ask(place.store, || {
                vault(place.store).and_then(|v| v.read(place))
            });
            *opened = Some((place.clone(), got));
        }
        match opened {
            Some((_, Ok(all))) => all.get(field).cloned().ok_or_else(|| {
                Trouble::Gone(format!(
                    "it is no longer in {}: enter it again in Settings",
                    place.store.name()
                ))
            }),
            Some((_, Err(trouble))) => Err(trouble.clone()),
            None => Err(closed("not read")),
        }
    })
}

/// A secret already read, without waiting for a store.
pub fn peek(place: &Place, field: &str) -> Option<String> {
    if busy() || !place.held.contains_key(field) {
        return None;
    }
    with_opened(|opened| match opened {
        Some((of, Ok(all))) if of == place => all.get(field).cloned(),
        _ => None,
    })
}

/// Lets the next task ask again after the user refused.
pub fn forget_trouble() {
    if busy() {
        return;
    }
    with_opened(|opened| {
        if matches!(opened, Some((_, Err(_)))) {
            *opened = None;
        }
    })
}

/// How the last read of `place` went; `None` before the first. Never waits.
pub fn state(place: &Place) -> Option<Result<(), Trouble>> {
    if busy() {
        return None;
    }
    with_opened(|opened| {
        opened
            .as_ref()
            .filter(|(of, _)| of == place)
            .map(|(_, got)| got.as_ref().map(|_| ()).map_err(Trouble::clone))
    })
}

/// Saves `changes` in `place`, then reads them back. When that fails, `place`
/// is as it was.
pub fn put(place: &mut Place, changes: &Secrets) -> Result<(), Trouble> {
    let mut new = place.clone();
    ask(place.store, || {
        let vault = vault(place.store)?;
        vault.put(&mut new, changes)?;
        let kept = check(vault.as_ref(), &new, changes);
        if kept.is_err() && new.item != place.item {
            let _ = vault.discard(&new);
        }
        kept
    })?;
    *place = new;
    Ok(())
}

/// Reads `field` from an item of the user's own from now on.
pub fn point(place: &mut Place, field: &str, reference: &str) -> Result<(), Trouble> {
    let mut new = place.clone();
    let typed = Secrets::from([(field.to_string(), String::new())]);
    ask(place.store, || {
        let vault = vault(place.store)?;
        // only that field: another one's trouble says nothing about it
        let mut only = place.clone();
        only.held = Secrets::from([(field.to_string(), reference.to_string())]);
        if !vault.read(&only)?.contains_key(field) {
            return Err(Trouble::Gone("that field is empty in 1Password".into()));
        }
        // a copy in the app's item would be left behind
        if place.owns(field) {
            vault.put(&mut new, &typed)?;
        }
        new.held.insert(field.to_string(), reference.to_string());
        with_opened(|opened| *opened = None);
        Ok(())
    })?;
    *place = new;
    Ok(())
}

fn check(vault: &dyn Vault, place: &Place, changes: &Secrets) -> Result<(), Trouble> {
    let now = match vault.read(place) {
        // cleared; what else is gone is said when it is needed
        Err(Trouble::Gone(_)) if changes.values().all(String::is_empty) => {
            with_opened(|opened| *opened = None);
            return Ok(());
        }
        got => got?,
    };
    if changes
        .iter()
        .any(|(f, v)| now.get(f).map_or("", |s| s) != v)
    {
        return Err(closed(format!(
            "{} did not keep what was saved",
            place.store.name()
        )));
    }
    with_opened(|opened| *opened = Some((place.clone(), Ok(now))));
    Ok(())
}

/// Reads every secret of `place`; an error when any is missing.
pub fn read_all(place: &Place) -> Result<Secrets, Trouble> {
    let all = ask(place.store, || vault(place.store)?.read(place))?;
    match place.held.keys().find(|f| !all.contains_key(*f)) {
        Some(field) => Err(Trouble::Gone(format!(
            "{} is no longer in {}: enter it again, or clear it, first",
            field.replace('_', " "),
            place.store.name()
        ))),
        None => Ok(all),
    }
}

/// Removes everything the app made in `place`.
pub fn discard(place: &Place) -> Result<(), Trouble> {
    ask(place.store, || vault(place.store)?.discard(place))
}

// ── the system's keychain ──────────────────────────────────────

struct Keychain;

impl Keychain {
    fn load(&self) -> Result<Secrets, Trouble> {
        let Some(bytes) = system::get()? else {
            return Ok(Secrets::new());
        };
        // where, not what: the parser's message can quote the entry
        serde_json::from_slice(&bytes).map_err(|_| {
            closed(format!(
                "the entry in {} is damaged",
                Store::Keychain.name()
            ))
        })
    }
}

impl Vault for Keychain {
    fn read(&self, place: &Place) -> Result<Secrets, Trouble> {
        let mut all = self.load()?;
        all.retain(|field, _| place.held.contains_key(field));
        Ok(all)
    }

    fn put(&self, place: &mut Place, changes: &Secrets) -> Result<(), Trouble> {
        let mut all = if place.held.is_empty() {
            Secrets::new()
        } else {
            self.load()?
        };
        let mut held = place.held.clone();
        for (field, value) in changes {
            if value.is_empty() {
                all.remove(field);
                held.remove(field);
            } else {
                all.insert(field.clone(), value.clone());
                held.insert(field.clone(), String::new());
            }
        }
        let bytes = serde_json::to_vec(&all).map_err(|e| closed(e.to_string()))?;
        system::set(&bytes)?;
        place.held = held;
        Ok(())
    }

    fn discard(&self, _: &Place) -> Result<(), Trouble> {
        system::delete()
    }
}

/// Tests never touch the real one.
#[cfg(test)]
mod system {
    use super::{closed, Trouble};

    thread_local! {
        pub static ENTRY: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) };
        pub static LOCKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn open() -> Result<(), Trouble> {
        match LOCKED.get() {
            true => Err(closed("the keychain is locked")),
            false => Ok(()),
        }
    }

    pub fn get() -> Result<Option<Vec<u8>>, Trouble> {
        open()?;
        Ok(ENTRY.with(|e| e.borrow().clone()))
    }

    pub fn set(bytes: &[u8]) -> Result<(), Trouble> {
        open()?;
        ENTRY.with(|e| *e.borrow_mut() = Some(bytes.to_vec()));
        Ok(())
    }

    pub fn delete() -> Result<(), Trouble> {
        open()?;
        ENTRY.with(|e| *e.borrow_mut() = None);
        Ok(())
    }
}

#[cfg(all(not(test), any(windows, target_os = "macos")))]
mod system {
    use super::{closed, Store, Trouble, ENTRY};
    use keyring::Error;

    fn entry() -> Result<keyring::Entry, Trouble> {
        keyring::Entry::new(ENTRY, "accounts").map_err(trouble)
    }

    fn trouble(e: Error) -> Trouble {
        let name = Store::Keychain.name();
        closed(match e {
            Error::TooLong(..) => format!("the secrets are too long for {name}"),
            Error::NoStorageAccess(_) => format!("{name} is locked"),
            Error::PlatformFailure(e) => format!("{name}: {e}"),
            _ => format!("{name} could not be used"),
        })
    }

    pub fn get() -> Result<Option<Vec<u8>>, Trouble> {
        match entry()?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(trouble(e)),
        }
    }

    pub fn set(bytes: &[u8]) -> Result<(), Trouble> {
        entry()?.set_secret(bytes).map_err(trouble)
    }

    pub fn delete() -> Result<(), Trouble> {
        match entry()?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(trouble(e)),
        }
    }
}

/// libsecret's own tool. It takes the secret on its standard input.
#[cfg(all(not(test), not(any(windows, target_os = "macos"))))]
mod system {
    use super::{closed, find_tool, run, Trouble, ENTRY, OP_TIME};

    const ATTRIBUTES: [&str; 4] = ["application", "media-ferry", "kind", "accounts"];

    fn secret_tool(args: &[&str], input: &[u8]) -> Result<super::Done, Trouble> {
        let tool = find_tool("secret-tool", &["/usr/bin"]).ok_or_else(|| {
            closed("secret-tool is not installed (package libsecret-tools or libsecret)")
        })?;
        let args: Vec<&str> = args.iter().chain(&ATTRIBUTES).copied().collect();
        run(&tool, &args, input, OP_TIME)
    }

    pub fn get() -> Result<Option<Vec<u8>>, Trouble> {
        let done = secret_tool(&["lookup"], b"")?;
        match (done.ok, done.err.trim().is_empty()) {
            (true, _) => Ok(Some(done.out)),
            // no such entry: it fails and says nothing
            (false, true) => Ok(None),
            (false, false) => Err(closed("the system keyring is locked or not running")),
        }
    }

    pub fn set(bytes: &[u8]) -> Result<(), Trouble> {
        let label = format!("--label={ENTRY}");
        match secret_tool(&["store", &label], bytes)?.ok {
            true => Ok(()),
            false => Err(closed("the system keyring is locked or not running")),
        }
    }

    pub fn delete() -> Result<(), Trouble> {
        secret_tool(&["clear"], b"").map(|_| ())
    }
}

// ── 1Password ──────────────────────────────────────────────────

/// Long enough to find a phone or a fingerprint.
#[cfg_attr(test, allow(dead_code))]
const OP_TIME: Duration = Duration::from_secs(120);

struct OnePassword {
    op: PathBuf,
    time: Duration,
}

impl OnePassword {
    fn op(&self, account: &str, args: &[&str], input: &[u8]) -> Result<Vec<u8>, Trouble> {
        let account = format!("--account={account}");
        let mut args = args.to_vec();
        if account.len() > "--account=".len() {
            args.push(&account);
        }
        let done = run(&self.op, &args, input, self.time)?;
        if done.ok {
            Ok(done.out)
        } else {
            Err(op_trouble(&done.err))
        }
    }

    fn item(&self, place: &Place) -> Result<Value, Trouble> {
        let vault = format!("--vault={}", place.vault);
        let args = ["item", "get", &place.item, &vault, "--format=json"];
        let out = self.op(&place.account, &args, b"")?;
        serde_json::from_slice(&out).map_err(|_| closed(UNREADABLE))
    }

    /// Makes the app's item with these secrets, and points `place` at it.
    fn create(&self, place: &mut Place, secrets: &Secrets) -> Result<(), Trouble> {
        let mut fields = vec![json!({
            "id": "notesPlain", "type": "STRING", "purpose": "NOTES", "label": "notesPlain",
            "value": "Accounts Media Ferry uses. It finds them by this item and its fields.",
        })];
        fields.extend(secrets.iter().map(|(f, v)| new_field(f, v)));
        let item = json!({ "title": ENTRY, "category": "SECURE_NOTE", "fields": fields });
        let vault = format!("--vault={}", place.vault);
        let mut args = vec!["item", "create", "--format=json"];
        if !place.vault.is_empty() {
            args.push(&vault);
        }
        args.push("-");
        let out = self.op(&place.account, &args, item.to_string().as_bytes())?;
        let made: Value = serde_json::from_slice(&out).map_err(|_| closed(UNREADABLE))?;
        let id = |v: &Value| v["id"].as_str().filter(|s| plain(s)).map(String::from);
        let (Some(item), Some(vault)) = (id(&made), id(&made["vault"])) else {
            return Err(closed(UNREADABLE));
        };
        place.item = item;
        place.vault = vault;
        self.note(place, &made, secrets)
    }

    /// Notes the reference of each secret now in the app's item.
    fn note(&self, place: &mut Place, item: &Value, secrets: &Secrets) -> Result<(), Trouble> {
        for field in secrets.keys() {
            let id = item["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|f| f["label"] == **field)
                .and_then(|f| f["id"].as_str())
                .filter(|s| plain(s))
                .ok_or_else(|| closed(UNREADABLE))?;
            let reference = format!("op://{}/{}/{id}", place.vault, place.item);
            place.held.insert(field.clone(), reference);
        }
        Ok(())
    }
}

const UNREADABLE: &str = "1Password's op answered with something Media Ferry cannot read";

fn new_field(field: &str, value: &str) -> Value {
    json!({ "id": field, "type": "CONCEALED", "label": field, "value": value })
}

/// Safe in a reference and in an argument.
fn plain(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// A reference the user typed or pasted (with or without quotes): checked, as
/// it goes into a template for `op`.
pub fn reference(typed: &str) -> Option<Result<String, String>> {
    let typed = typed.trim().trim_matches('"');
    let path = typed.strip_prefix("op://")?;
    let parts: Vec<&str> = path.split('/').collect();
    let named = |p: &&str| {
        !p.trim().is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c))
    };
    Some(
        if (3..=4).contains(&parts.len()) && parts.iter().all(named) {
            Ok(typed.to_string())
        } else {
            Err("not a secret reference: in 1Password, choose Copy Secret Reference on the field (names with other characters need their IDs)".into())
        },
    )
}

impl Vault for OnePassword {
    /// All in one call, so the user is asked once. Each secret is between
    /// marks made up for this call, so nothing in it can pass for another.
    fn read(&self, place: &Place) -> Result<Secrets, Trouble> {
        if place.held.is_empty() {
            return Ok(Secrets::new());
        }
        let mark = nonce();
        let mut template = String::new();
        for (field, reference) in &place.held {
            template += &format!("<{mark}:{field}>{{{{ {reference} }}}}</{mark}:{field}>\n");
        }
        let out = self.op(&place.account, &["inject"], template.as_bytes())?;
        let out = String::from_utf8(out).map_err(|_| closed(UNREADABLE))?;
        let mut all = Secrets::new();
        for field in place.held.keys() {
            let value = out
                .split_once(&format!("<{mark}:{field}>"))
                .and_then(|(_, rest)| rest.split_once(&format!("</{mark}:{field}>")))
                .ok_or_else(|| closed(UNREADABLE))?
                .0;
            if !value.is_empty() {
                all.insert(field.clone(), value.to_string());
            }
        }
        Ok(all)
    }

    fn put(&self, place: &mut Place, changes: &Secrets) -> Result<(), Trouble> {
        let mut new = place.clone();
        // the user's own items are only read: a new value goes to the app's
        // item, and clearing one lets go of the reference
        let (set, clear): (Vec<_>, Vec<_>) = changes.iter().partition(|(_, v)| !v.is_empty());
        let set: Secrets = set
            .into_iter()
            .map(|(f, v)| (f.clone(), v.clone()))
            .collect();
        let clear: Vec<&String> = clear
            .into_iter()
            .map(|(f, _)| f)
            .filter(|f| place.owns(f))
            .collect();
        let edits = !set.is_empty() || !clear.is_empty();
        if !place.item.is_empty() && edits {
            match self.item(place) {
                Ok(mut item) => {
                    // the whole item goes back, with what the user added to it
                    let fields = item["fields"]
                        .as_array_mut()
                        .ok_or_else(|| closed(UNREADABLE))?;
                    let blanks = clear.iter().map(|f| (f.as_str(), ""));
                    for (field, value) in set
                        .iter()
                        .map(|(f, v)| (f.as_str(), v.as_str()))
                        .chain(blanks)
                    {
                        match fields.iter_mut().find(|f| f["label"] == *field) {
                            Some(f) => f["value"] = value.into(),
                            None => fields.push(new_field(field, value)),
                        }
                    }
                    let vault = format!("--vault={}", place.vault);
                    let args = ["item", "edit", &place.item, &vault, "--format=json"];
                    self.op(&place.account, &args, item.to_string().as_bytes())?;
                    let now = self.item(place)?;
                    let left = |f: &Value| f["value"].as_str().is_some_and(|v| !v.is_empty());
                    let fields = now["fields"].as_array().into_iter().flatten();
                    if fields
                        .into_iter()
                        .any(|f| clear.iter().any(|c| f["label"] == ***c) && left(f))
                    {
                        return Err(closed("1Password did not clear it: delete it there"));
                    }
                    self.note(&mut new, &now, &set)?;
                }
                // only for clearing: what else was in it is said to be gone,
                // and has to be cleared or typed again first
                Err(Trouble::Gone(_)) if set.is_empty() => {}
                Err(Trouble::Gone(_)) => {
                    if place
                        .held
                        .keys()
                        .any(|f| place.owns(f) && !set.contains_key(f))
                    {
                        return Err(Trouble::Gone(
                            "the Media Ferry item is no longer in 1Password: restore it there, or clear the secrets it held".into(),
                        ));
                    }
                    new.item.clear();
                    self.create(&mut new, &set)?;
                }
                Err(e) => return Err(e),
            }
        } else if !set.is_empty() {
            self.create(&mut new, &set)?;
        }
        for (field, _) in changes.iter().filter(|(_, v)| v.is_empty()) {
            new.held.remove(field);
        }
        *place = new;
        Ok(())
    }

    /// Archived, not deleted: 1Password keeps it for a while.
    fn discard(&self, place: &Place) -> Result<(), Trouble> {
        if place.item.is_empty() {
            return Ok(());
        }
        let vault = format!("--vault={}", place.vault);
        let args = ["item", "delete", &place.item, &vault, "--archive"];
        match self.op(&place.account, &args, b"") {
            Ok(_) | Err(Trouble::Gone(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// What `op`'s complaint means. Its own words are not shown: they can name
/// items, and nothing says they never quote one.
/// macOS 27 keeps `op` from the 1Password app's data, without asking, until
/// the terminal it runs in is allowed. `op` then says it has no accounts, as
/// it does when the integration is off. Settings shows one line: the README has
/// the steps for both.
const NO_ACCOUNT: &str = if cfg!(target_os = "macos") {
    "op sees no account: allow your terminal in macOS Privacy ▸ Files & Folders (see README)"
} else {
    "op found no 1Password account: in the 1Password app, turn on Settings ▸ Developer ▸ Integrate with 1Password CLI, then try again"
};

fn op_trouble(said: &str) -> Trouble {
    let err = said.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| err.contains(w));
    if says(&["multiple accounts"]) {
        closed("there are several 1Password accounts: name one after the vault, as in Private@my.1password.com")
    } else if says(&["dismissed", "denied", "cancel", "authorization"]) {
        closed("1Password was not unlocked")
    } else if says(&["signed in", "connecting to desktop app", "delegated"]) {
        // the integration can be on and still fail: only op knows why
        closed(format!("1Password did not sign op in ({})", op_words(said)))
    } else if says(&["sign in", "signin", "no account", "desktop app", "integrat"]) {
        closed(NO_ACCOUNT)
    } else if says(&["isn't a vault", "vault not found"]) {
        closed("there is no such vault in 1Password")
    } else if says(&[
        "isn't an item",
        "isn't a field",
        "does not have a field",
        "not found",
        "could not find",
    ]) {
        Trouble::Gone("1Password has no such item or field".into())
    } else {
        closed("1Password's op failed")
    }
}

/// The last thing `op` said, without its date. Only for trouble signing in:
/// other messages could quote what it was given.
fn op_words(said: &str) -> String {
    let line = said.lines().rfind(|l| l.contains("[ERROR]"));
    let line = line.or_else(|| said.lines().next()).unwrap_or_default();
    let words = line.split_whitespace();
    let words = words.skip_while(|w| {
        *w == "[ERROR]"
            || w.chars()
                .all(|c| c.is_ascii_digit() || c == '/' || c == ':')
    });
    let text = words.collect::<Vec<_>>().join(" ");
    text.chars().filter(|c| !c.is_control()).take(160).collect()
}

#[cfg_attr(test, allow(dead_code))]
fn find_op() -> Option<PathBuf> {
    let known: &[&str] = if cfg!(windows) {
        &[]
    } else {
        &["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"]
    };
    find_tool("op", known)
}

/// A program in one of these folders, else on the `PATH`. Never one relative
/// to the current folder, and never one a settings file names.
fn find_tool(name: &str, known: &[&str]) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    known
        .iter()
        .map(PathBuf::from)
        .chain(std::env::split_paths(&path))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&file))
        .find(|p| p.is_file())
}

/// Not a secret: it only has to be absent from the secrets themselves.
fn nonce() -> String {
    use std::hash::{BuildHasher, Hasher};
    let random = || {
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    format!("mf{:016x}{:016x}", random(), random())
}

struct Done {
    ok: bool,
    out: Vec<u8>,
    err: String,
}

/// Keeps a tool off this app's terminal. `op` writes its questions (which
/// account, a password) straight to the terminal, past the pipes, and waits
/// for an answer there. Without one it fails and says why.
fn detach(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no memory
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Runs a tool with `input`, for no longer than `time`. Its output stays in
/// memory.
fn run(tool: &Path, args: &[&str], input: &[u8], time: Duration) -> Result<Done, Trouble> {
    let name = tool.file_stem().unwrap_or_default().to_string_lossy();
    let failed = |e: std::io::Error| closed(format!("{name} could not be run: {e}"));
    let mut command = Command::new(tool);
    detach(&mut command);
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let mut stdin = child.stdin.take();
    let input = input.to_vec();
    std::thread::spawn(move || {
        if let Some(pipe) = stdin.as_mut() {
            let _ = pipe.write_all(&input);
        }
    });
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(failed)? {
            Some(status) => break status,
            None if started.elapsed() > time => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(closed(format!("{name} did not answer in time")));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    // a helper it leaves running may hold the pipes open
    let wait = Duration::from_secs(5);
    Ok(Done {
        ok: status.success(),
        out: out
            .recv_timeout(wait)
            .map_err(|_| closed(format!("{name} did not finish")))?,
        err: String::from_utf8_lossy(&err.recv_timeout(wait).unwrap_or_default()).into_owned(),
    })
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = send.send(bytes);
    });
    receive
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! { static OP: RefCell<Option<PathBuf>> = const { RefCell::new(None) } }

    /// The stores tests use: a keychain in memory, and [`FakeOp`].
    pub fn stand_in(store: Store) -> Result<Box<dyn Vault>, Trouble> {
        match store {
            Store::File => Err(closed("the credentials file is not a vault")),
            Store::Keychain => Ok(Box::new(Keychain)),
            Store::OnePassword => Ok(Box::new(OnePassword {
                op: OP
                    .with(|o| o.borrow().clone())
                    .ok_or_else(|| closed("op is not installed"))?,
                time: Duration::from_secs(20),
            })),
        }
    }

    pub fn lock_keychain(locked: bool) {
        system::LOCKED.set(locked);
        with_opened(|o| *o = None);
    }

    pub fn keychain_entry() -> Option<String> {
        system::ENTRY.with(|e| {
            let bytes = e.borrow().clone()?;
            Some(String::from_utf8(bytes).unwrap())
        })
    }

    /// As after a restart.
    pub fn close_stores() {
        with_opened(|o| *o = None);
    }

    /// Acts like the parts of `op` the app uses, as its documentation has
    /// them, on items in a file; logs each call's arguments.
    #[cfg(unix)]
    pub struct FakeOp(pub tempfile::TempDir);

    #[cfg(unix)]
    impl FakeOp {
        pub fn install() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let op = dir.path().join("op");
            let script = include_str!("../tests/fake_op.py");
            std::fs::write(&op, script).unwrap();
            std::fs::set_permissions(&op, std::fs::Permissions::from_mode(0o755)).unwrap();
            let fake = Self(dir);
            fake.write("items.json", "{}");
            OP.with(|o| *o.borrow_mut() = Some(op));
            fake
        }

        pub fn write(&self, file: &str, text: &str) {
            std::fs::write(self.0.path().join(file), text).unwrap();
        }

        /// "" (works), "dismissed", "hang", "garbage", "forgets".
        pub fn mode(&self, mode: &str) {
            self.write("mode", mode);
            close_stores();
        }

        pub fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.0.path().join(file)).unwrap_or_default()
        }

        pub fn items(&self) -> Value {
            serde_json::from_str(&self.read("items.json")).unwrap()
        }

        pub fn calls(&self) -> usize {
            self.read("args.log").lines().count()
        }
    }

    pub fn secrets(pairs: &[(&str, &str)]) -> Secrets {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn place(store: Store) -> Place {
        Place {
            store,
            ..Place::default()
        }
    }

    /// Quotes, line breaks, template and reference syntax, other alphabets.
    #[cfg(unix)]
    const ODD: &str = "a\"b'\\c\r\n</x>{{ op://Private/Own/password }} $HOME ñ🔑\n";

    #[cfg(unix)]
    #[test]
    fn one_password_keeps_changes_and_clears() {
        let op = FakeOp::install();
        let mut p = place(Store::OnePassword);
        put(&mut p, &secrets(&[("a_token", ODD), ("b_key", "s3cret-b")])).unwrap();
        assert!(p.owns("a_token") && p.owns("b_key"));
        close_stores();
        assert_eq!(secret(&p, "a_token").unwrap(), ODD);
        assert_eq!(secret(&p, "b_key").unwrap(), "s3cret-b");
        assert_eq!(secret(&p, "c_key").unwrap(), "");

        // the user's own notes and fields in it survive a change
        let mut items = op.items();
        let item = &mut items[&p.item];
        item["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "mine", "type": "STRING", "label": "mine", "value": "keep"}));
        item["tags"] = json!(["home"]);
        op.write("items.json", &items.to_string());
        put(&mut p, &secrets(&[("b_key", "s3cret-2")])).unwrap();
        put(&mut p, &secrets(&[("a_token", "")])).unwrap();
        assert_eq!(p.held.keys().collect::<Vec<_>>(), ["b_key"]);
        let text = op.items()[&p.item].to_string();
        assert!(text.contains("keep") && text.contains("home"), "{text}");
        assert!(
            text.contains("s3cret-2") && !text.contains("HOME"),
            "{text}"
        );
        assert_eq!(op.items().as_object().unwrap().len(), 1);

        // archived, not deleted
        discard(&p).unwrap();
        assert_eq!(op.items()[&p.item]["archived"], true);
        // no secret was ever an argument
        assert!(!op.read("args.log").contains("s3cret"));
        assert!(!op.read("args.log").contains("HOME"));
    }

    #[cfg(unix)]
    #[test]
    fn the_users_own_items_are_only_read() {
        let op = FakeOp::install();
        let own = json!({"Own": {"id": "Own", "title": "Own", "vault": {"id": "Private"},
            "fields": [{"id": "password", "label": "password", "type": "CONCEALED", "value": "mine"},
                       {"id": "empty", "label": "empty", "type": "CONCEALED", "value": ""}]}});
        op.write("items.json", &own.to_string());
        let mut p = place(Store::OnePassword);
        for bad in ["op://Private/Own/none", "op://Private/Own/empty"] {
            assert!(matches!(
                point(&mut p, "a_token", bad),
                Err(Trouble::Gone(_))
            ));
            assert!(p.held.is_empty());
        }
        point(&mut p, "a_token", "op://Private/Own/password").unwrap();
        assert_eq!(p.points_to("a_token"), Some("op://Private/Own/password"));
        assert_eq!(secret(&p, "a_token").unwrap(), "mine");

        // a new value goes to the app's own item, and pointing back clears it there
        put(&mut p, &secrets(&[("a_token", "typed")])).unwrap();
        assert!(p.owns("a_token"));
        assert_eq!(secret(&p, "a_token").unwrap(), "typed");
        point(&mut p, "a_token", "op://Private/Own/password").unwrap();
        assert!(!op.items()[&p.item].to_string().contains("typed"));
        put(&mut p, &secrets(&[("a_token", "")])).unwrap();
        assert!(p.held.is_empty());
        discard(&p).unwrap();
        assert_eq!(op.items()["Own"], own["Own"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_refusal_is_not_an_empty_store() {
        let op = FakeOp::install();
        let mut p = place(Store::OnePassword);
        put(&mut p, &secrets(&[("a_token", "s3cret")])).unwrap();
        op.mode("dismissed");
        let calls = op.calls();
        for _ in 0..3 {
            let why = secret(&p, "a_token").unwrap_err();
            assert_eq!(why, closed("1Password was not unlocked"));
        }
        assert_eq!(
            op.calls(),
            calls + 1,
            "asked once in a task, not three times"
        );
        assert!(matches!(state(&p), Some(Err(_))));
        // nothing is saved over what could not be read
        let (before, items) = (p.clone(), op.items());
        assert!(put(&mut p, &secrets(&[("a_token", "new")])).is_err());
        assert_eq!((&p, op.items()), (&before, items));

        // the next task may ask again
        op.write("mode", "");
        assert!(secret(&p, "a_token").is_err());
        forget_trouble();
        assert_eq!(secret(&p, "a_token").unwrap(), "s3cret");

        // what it says stays out of messages, and nonsense is no secret
        op.mode("garbage");
        let why = secret(&p, "a_token").unwrap_err();
        assert!(!why.to_string().contains("s3cret"), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_item_is_said_to_be_missing() {
        let op = FakeOp::install();
        let mut p = place(Store::OnePassword);
        put(&mut p, &secrets(&[("a_token", "a"), ("b_key", "b")])).unwrap();
        op.write("items.json", "{}");
        close_stores();
        assert!(matches!(secret(&p, "a_token"), Err(Trouble::Gone(_))));
        // typing one would drop the other without a word
        assert!(put(&mut p, &secrets(&[("a_token", "new")])).is_err());
        put(&mut p, &secrets(&[("b_key", "")])).unwrap();
        put(&mut p, &secrets(&[("a_token", "new")])).unwrap();
        close_stores();
        assert_eq!(secret(&p, "a_token").unwrap(), "new");

        // it takes the secret and does not keep it: no stray item, no change
        op.write("items.json", "{}");
        op.mode("forgets");
        let mut fresh = place(Store::OnePassword);
        assert!(put(&mut fresh, &secrets(&[("a_token", "x")])).is_err());
        assert_eq!(fresh, place(Store::OnePassword));
        let items = op.items();
        assert!(items
            .as_object()
            .unwrap()
            .values()
            .all(|i| i["archived"] == true));
    }

    #[test]
    fn a_failed_sign_in_says_what_op_said() {
        let said =
            "[ERROR] 2026/12/22 08:42:30 connecting to desktop app: read: connection reset\n";
        let why = op_trouble(said).to_string();
        assert!(
            why.contains("(connecting to desktop app: read: connection reset)"),
            "{why}"
        );
        assert!(!why.contains("turn on"), "{why}");
        // other messages may quote a secret
        let why = op_trouble("[ERROR] 2026/12/22 08:42:30 bad value s3cret").to_string();
        assert!(!why.contains("s3cret"), "{why}");
    }

    /// It would write over the app, and wait for an answer nobody can see.
    #[cfg(unix)]
    #[test]
    fn op_cannot_ask_in_the_terminal() {
        let op = FakeOp::install();
        op.mode("no account");
        let mut p = place(Store::OnePassword);
        let why = put(&mut p, &secrets(&[("a_token", "s3cret")])).unwrap_err();
        let advice = if cfg!(target_os = "macos") {
            "Files & Folders"
        } else {
            "Integrate with 1Password CLI"
        };
        assert!(why.to_string().contains(advice), "{why}");
        assert_eq!(op.read("terminal"), "none");
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_that_hangs_is_stopped() {
        let op = FakeOp::install();
        op.mode("hang");
        let started = Instant::now();
        let tool = op.0.path().join("op");
        let got = run(&tool, &["inject"], b"", Duration::from_millis(500));
        assert!(matches!(got, Err(Trouble::Closed(why)) if why.contains("in time")));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_locked_keychain_is_not_an_empty_one() {
        let mut p = place(Store::Keychain);
        put(&mut p, &secrets(&[("a_token", "a"), ("b_key", "b")])).unwrap();
        lock_keychain(true);
        assert!(matches!(secret(&p, "a_token"), Err(Trouble::Closed(_))));
        assert!(put(&mut p, &secrets(&[("c_key", "c")])).is_err());
        lock_keychain(false);
        assert_eq!(secret(&p, "a_token").unwrap(), "a");
        put(&mut p, &secrets(&[("a_token", "")])).unwrap();
        assert_eq!(keychain_entry().unwrap(), r#"{"b_key":"b"}"#);
        // removed by someone else
        discard(&p).unwrap();
        close_stores();
        assert!(matches!(secret(&p, "b_key"), Err(Trouble::Gone(_))));
        assert!(read_all(&p).is_err());
    }

    #[test]
    fn only_references_are_taken_as_references() {
        assert!(reference("tok_123").is_none());
        for good in ["op://Private/Navidrome/password", "\"op://a b/c/d e/f\""] {
            assert!(reference(good).unwrap().is_ok(), "{good}");
        }
        for bad in [
            "op://",
            "op://a/b",
            "op://a/b/c/d/e",
            "op://a//c",
            "op://a/b/c }} {{ op://x/y/z",
            "op://$HOME/b/c",
        ] {
            assert!(reference(bad).unwrap().is_err(), "{bad}");
        }
    }

    #[test]
    fn tools_come_from_whole_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = format!("mf-tool{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(dir.path().join(&file), "").unwrap();
        let known = dir.path().to_string_lossy().into_owned();
        assert_eq!(
            find_tool("mf-tool", &[&known]),
            Some(dir.path().join(&file))
        );
        assert_eq!(find_tool("mf-tool", &[".", "bin"]), None);
    }
}
