//! Which of the two apps this build is: Media Ferry, which GitHub Actions
//! builds for the signed releases, or Media Ferry Dev, which is any build made
//! elsewhere. They have their own names, icons and shortcuts, so both can be
//! installed on one computer.
//!
//! Decided when it is compiled: GitHub sets `GITHUB_ACTIONS` in every workflow.
//! Cargo builds again when it changes. Nothing at run time can switch it.

/// This is Media Ferry Dev.
pub const DEV: bool = option_env!("GITHUB_ACTIONS").is_none();

pub const APP_TITLE: &str = "Media Ferry";
/// The app's name before it carried more than Walkmans: its folders are still read.
pub const OLD_APP_TITLE: &str = "Walkman Sync";

/// The name on the shortcuts, their windows and the data folder of this app.
/// Accounts and downloaded tools are in [`APP_TITLE`]'s, for both.
pub const TITLE: &str = if DEV { "Media Ferry Dev" } else { APP_TITLE };

pub const ICON_ICO: &[u8] = if DEV {
    include_bytes!("../assets/media-ferry-dev.ico")
} else {
    include_bytes!("../assets/media-ferry.ico")
};
pub const ICON_PNG: &[u8] = if DEV {
    include_bytes!("../assets/media-ferry-dev.png")
} else {
    include_bytes!("../assets/media-ferry.png")
};

/// The logo's two colours, as in the icon.
pub const LOGO: (u8, u8, u8) = if DEV { (56, 152, 255) } else { (255, 176, 32) };
pub const LOGO_SOFT: (u8, u8, u8) = if DEV {
    (150, 205, 255)
} else {
    (255, 207, 115)
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_github_builds_the_production_app() {
        let github = std::env::var_os("GITHUB_ACTIONS").is_some();
        assert_eq!(DEV, !github);
        assert_eq!(TITLE == "Media Ferry", github);
    }

    #[test]
    fn the_icon_is_in_the_logo_colours() {
        let icon = image::load_from_memory(ICON_PNG).unwrap().to_rgb8();
        let has = |c: (u8, u8, u8)| icon.pixels().any(|p| p.0 == [c.0, c.1, c.2]);
        assert!(has(LOGO) && has(LOGO_SOFT));
    }
}
