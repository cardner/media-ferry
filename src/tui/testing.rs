//! What the tests of several screens share.

use super::{draw, App};

/// What a task hands over for `report`, with these settings.
pub(super) fn found(
    config: &crate::sync::AppConfig,
    report: crate::sync::ScanReport,
) -> Option<(crate::sync::ScanReport, crate::sync::Changes)> {
    let changes = crate::sync::Changes::of(config, &report);
    Some((report, changes))
}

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

/// Enough of an App for Settings, with nothing of this computer's in it.
pub(super) fn settings_app(kind: &str) -> App {
    let mut app = App::new();
    app.config.settings = crate::walkman::SyncSettings::default();
    app.config.credentials = Default::default();
    app.config.set_device_kind(kind);
    app
}
