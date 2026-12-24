//! What the tests of several screens share.

use super::{draw, App};

pub(super) fn render(app: &App, w: u16, h: u16) -> String {
    let backend = ratatui::backend::TestBackend::new(w, h);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, app)).unwrap();
    let buf = terminal.backend().buffer();
    let mut body = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            body.push_str(buf[(x, y)].symbol());
        }
        body.push('\n');
    }
    body
}
