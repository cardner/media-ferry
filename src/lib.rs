//! Media Ferry — carries a music library, playlists, likes and scrobbles to and from Walkmans, iPods and Android players.

pub mod adb;
pub mod art;
pub mod audiomuse;
pub mod badge;
pub mod catalog;
pub mod copy;
pub mod credentials;
pub mod eject;
pub mod ferry;
pub mod ipod;
pub mod keepawake;
pub mod keys;
pub mod launch;
pub mod likes;
pub mod listenbrainz;
pub mod manifest;
pub mod navidrome;
pub mod night;
pub mod paths;
pub mod picker;
pub mod playlists;
pub mod podcast;
mod private_file;
pub mod rain;
pub mod secrets;
pub mod selection;
pub mod sprites;
pub mod storage;
pub mod sync;
pub mod tasklog;
pub mod termimg;
pub mod theme;
pub mod trace;
pub mod tui;
pub mod walkman;
pub mod zune;

pub fn run(args: &[String]) -> i32 {
    paths::load_dotenv();
    if args.iter().any(|a| a == "--install-shortcut") {
        match launch::install_shortcut() {
            Ok(paths) => {
                for path in &paths {
                    println!("{}", path.display());
                }
                if cfg!(windows) {
                    println!("Pin Media Ferry from the Start Menu or the desktop.");
                } else {
                    println!(
                        "Double-click Media Ferry on the Desktop, or drag it from Applications to the Dock."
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
            "Media Ferry\n\n  media-ferry                 open the dashboard\n  media-ferry --install-shortcut   Desktop + Start Menu / Applications\n"
        );
        0
    } else {
        paths::protect_data();
        credentials::retire_old_file();
        launch::refresh_shortcuts();
        match tui::run() {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("{err}");
                1
            }
        }
    }
}
