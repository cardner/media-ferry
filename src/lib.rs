//! Media Ferry — carries a music library, playlists, likes and scrobbles to and from Walkmans, iPods and Android players.

pub mod adb;
pub mod art;
pub mod audiomuse;
pub mod badge;
pub mod catalog;
pub mod channel;
pub mod copy;
pub mod credentials;
pub mod eject;
pub mod ferry;
mod id3;
pub mod ipod;
pub mod keepawake;
pub mod keys;
pub mod launch;
pub mod library;
pub mod likes;
pub mod listenbrainz;
pub mod manifest;
pub mod musicos;
pub mod navidrome;
pub mod night;
pub mod paths;
pub mod picker;
pub mod player;
pub mod playlists;
pub mod podcast;
mod private_file;
pub mod rain;
pub mod scrobble_log;
pub mod secrets;
pub mod selection;
pub mod settings;
pub mod signature;
pub mod song_key;
pub mod sprites;
pub mod storage;
pub mod sync;
pub mod tasklog;
pub mod termimg;
pub mod trace;
pub mod tui;
mod ui;
pub mod update;
mod util;
pub mod walkman;
pub mod welcome;
pub mod zune;

/// `--uninstall`: the program and its shortcuts go, settings stay. Secrets in
/// another store would be left there unseen, so that needs a second yes.
fn uninstall(sure: bool) -> i32 {
    let store = credentials::Credentials::load_stored().map(|c| c.place.store);
    if let Some(store) = store.ok().filter(|s| *s != secrets::Store::File) {
        println!("Your tokens and passwords are in {}.", store.name());
        if !sure {
            println!(
                "To bring them back first, open Media Ferry and set Settings > Accounts > Keep secrets in to the credentials file\n\
                 To leave them there and uninstall now: media-ferry --uninstall --yes\n\
                 Nothing was removed."
            );
            return 1;
        }
    }
    let (removed, kept) = match launch::uninstall() {
        Ok(done) => done,
        Err(e) => {
            eprintln!("could not uninstall: {e}");
            return 1;
        }
    };
    for path in &removed {
        println!("removed {}", path.display());
    }
    for why in &kept {
        eprintln!("could not remove {why}");
    }
    println!("Your settings, catalog and downloads were kept in:");
    let accounts = credentials::Credentials::path();
    let mut folders = vec![paths::data_root()];
    folders.extend(accounts.parent().map(|p| p.to_path_buf()));
    folders.dedup();
    for folder in folders {
        println!("  {}", folder.display());
    }
    i32::from(!kept.is_empty())
}

pub fn run(args: &[String]) -> i32 {
    let has = |name: &str| args.iter().any(|a| a == name);
    if has("--version") || has("-V") {
        println!("media-ferry {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    crate::credentials::load_dotenv();
    if has("--uninstall") {
        return uninstall(has("--yes"));
    }
    if args.iter().any(|a| a == "--install-shortcut") {
        match launch::install_shortcut() {
            Ok(paths) => {
                for path in &paths {
                    println!("{}", path.display());
                }
                if cfg!(windows) {
                    println!("Pin {} from the Start Menu or the desktop.", channel::TITLE);
                } else {
                    println!(
                        "Double-click {} on the Desktop, or drag it from Applications to the Dock.",
                        channel::TITLE
                    );
                }
                0
            }
            Err(err) => {
                eprintln!("could not install the shortcut: {err}");
                1
            }
        }
    } else if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "{}\n\n  media-ferry                 open the dashboard\n  media-ferry --install-shortcut   Desktop + Start Menu / Applications\n  media-ferry --uninstall          remove the program and shortcuts, keep settings\n  media-ferry --version\n",
            channel::TITLE
        );
        0
    } else {
        paths::protect_data();
        credentials::retire_old_file();
        launch::refresh_shortcuts();
        match tui::run() {
            Ok(tui::Next::Quit) => 0,
            Ok(tui::Next::Restart) => update::restart(),
            Err(err) => {
                eprintln!("{err}");
                launch::hold_window();
                1
            }
        }
    }
}
