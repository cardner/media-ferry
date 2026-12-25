//! What the tests of several screens share.

use super::task::TaskResult;
use super::{draw, App, Screen};
use crate::player::PlayerKind;
use crate::sync::confirmed::Preview;
use crate::sync::{AppConfig, ScanReport};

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

pub(super) fn devices_app() -> App {
    use crate::walkman::{DetectedDevice, DeviceProfile};
    let mut app = App::new();
    let settings = &mut app.config.settings;
    settings.devices.clear();
    settings.devices.insert(
        "aaaa0001".into(),
        DeviceProfile {
            name: "Black Walkman".into(),
            internal_serial: "aaaa0001".into(),
            device_kind: PlayerKind::Cinder,
            ..DeviceProfile::default()
        },
    );
    settings.devices.insert(
        "cccc0003".into(),
        DeviceProfile {
            name: "WM1A".into(),
            internal_serial: "cccc0003".into(),
            device_kind: PlayerKind::Stock,
            model: "NW-WM1A".into(),
            ..DeviceProfile::default()
        },
    );
    settings.active_device = "aaaa0001".into();
    app.config.detected = vec![
        DetectedDevice {
            internal: "/Volumes/WALKMAN/MUSIC".into(),
            sd: "/Volumes/SD/MUSIC".into(),
            kind: PlayerKind::Cinder,
            label: "WALKMAN".into(),
            internal_serial: "aaaa0001".into(),
            sd_serial: "bbbb0002".into(),
            total: 64 << 30,
            free: 12 << 30,
            model: "NW-ZX300".into(),
            evident_kind: Some(PlayerKind::Cinder),
        },
        DetectedDevice {
            internal: "/Volumes/IPOD/Music".into(),
            kind: PlayerKind::Ipod,
            label: "IPOD".into(),
            internal_serial: "dddd0004".into(),
            total: 160 << 30,
            free: 90 << 30,
            ..DetectedDevice::default()
        },
    ];
    app.screen = Screen::Devices;
    app
}

/// Enough of an App for Settings, with nothing of this computer's in it.
pub(super) fn settings_app(kind: PlayerKind) -> App {
    let mut app = App::new();
    app.config.settings = crate::walkman::SyncSettings::default();
    app.config.credentials = Default::default();
    app.config.set_device_kind(kind);
    app
}

/// How the preview of a sync ends.
pub(super) fn sync_preview(logs: Vec<String>, config: AppConfig, report: ScanReport) -> TaskResult {
    let preview = Preview {
        logs,
        report,
        playlists: None,
    };
    TaskResult::sync_preview(config, preview, None)
}
