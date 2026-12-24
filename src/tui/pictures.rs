//! Real pictures (player photos, podcast covers) in terminals that can show
//! them. A frame says which it wants; they are put up after it is drawn.

use std::sync::Arc;

use anyhow::Result;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use super::{draw, App};
use crate::sprites::{self, Picture};

thread_local! {
    /// The terminal's picture protocol, when `run` found one. Tests and
    /// other terminals draw text sprites.
    pub(super) static IMAGE_PROTOCOL: std::cell::Cell<Option<crate::termimg::Protocol>> =
        const { std::cell::Cell::new(None) };
    /// A terminal cell's width over its height, in pixels.
    pub(super) static CELL_ASPECT: std::cell::Cell<f64> = const { std::cell::Cell::new(0.5) };
    /// Player pictures the last frame wants on screen, and whether the
    /// player is plugged in.
    pub(super) static PLACEMENTS: std::cell::RefCell<Vec<(crate::termimg::Placement, Picture, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Podcast covers the last frame wants on screen, with their PNGs.
    pub(super) static COVERS: std::cell::RefCell<Vec<(crate::termimg::Placement, Arc<Vec<u8>>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A picture id per player model and state, for the terminal's image cache.
pub(super) fn image_id(picture: Picture, connected: bool) -> u32 {
    1 + picture as u32 * 2 + u32::from(connected)
}

/// A terminal cell's width over its height, from the window's pixel size
/// when the terminal reports it (else the usual 1:2).
pub(super) fn measure_cells() {
    if let Ok(size) = crossterm::terminal::window_size() {
        if size.width > 0 && size.height > 0 && size.columns > 0 && size.rows > 0 {
            let w = f64::from(size.width) / f64::from(size.columns);
            let h = f64::from(size.height) / f64::from(size.rows);
            CELL_ASPECT.set((w / h).clamp(0.25, 1.0));
        }
    }
}

/// Put the pictures the last frame asked for on screen: players or covers.
pub(super) fn show_pictures(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    images: &mut crate::termimg::Images,
    app: &App,
) -> Result<()> {
    let wanted = PLACEMENTS.take();
    let covers = COVERS.take();
    let places: Vec<crate::termimg::Placement> = wanted
        .iter()
        .map(|w| w.0.clone())
        .chain(covers.iter().map(|c| c.0.clone()))
        .collect();
    if !images.changed(&places) {
        return Ok(());
    }
    if images.protocol() == crate::termimg::Protocol::Iterm && !images.same_spots(&places) {
        // iTerm2 pictures live in the text grid: repaint every cell to wipe
        // the old ones out before placing the new.
        terminal.clear()?;
        terminal.draw(|f| draw(f, app))?;
        PLACEMENTS.with_borrow_mut(Vec::clear);
        COVERS.with_borrow_mut(Vec::clear);
    }
    let png = |id: u32| {
        if let Some((_, png)) = covers.iter().find(|c| c.0.image == id) {
            return Arc::clone(png);
        }
        wanted
            .iter()
            .find(|w| w.0.image == id)
            .map(|(_, picture, connected)| sprites::png(*picture, *connected))
            .unwrap_or_default()
    };
    images.show(&mut std::io::stdout(), &places, png)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The terminal keeps a picture under its id: two with one id would show
    /// a Zune as a Walkman.
    #[test]
    fn every_picture_has_an_id_of_its_own() {
        let all = [
            Picture::Ipod,
            Picture::A55,
            Picture::Wm1a,
            Picture::Zx500,
            Picture::Zune,
            Picture::ZuneHd,
        ];
        let ids: std::collections::HashSet<u32> = all
            .iter()
            .flat_map(|p| [image_id(*p, true), image_id(*p, false)])
            .collect();
        assert_eq!(ids.len(), 2 * all.len());
    }
}
