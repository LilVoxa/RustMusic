//! Reusable Flacora application and extension engine.
//!
//! The standalone application and integrations such as RustMusic use this same state and
//! persistence. Only `ui` and the original Rune window require the `standalone` feature.

pub mod app;
pub mod catalog;
pub mod extension_updates;
pub mod extensions;
pub mod jobs;
pub mod library;
pub mod output;
pub mod protocol;
pub mod runner;
pub mod services;
pub mod store;
pub mod track_links;
pub mod workflow;

#[cfg(all(feature = "standalone", test))]
mod app_tests {
    include!("app/tests.rs");
}

#[cfg(feature = "standalone")]
mod test_support {
    pub fn on_key(app: &mut crate::app::App, event: &rune::KeyEvent, _tx: &mut rune::Tx) -> bool {
        if event.key == rune::Key::Escape {
            app.dismiss_page_overlays();
            true
        } else {
            false
        }
    }

    pub fn poll(app: &mut crate::app::App, clock: f64, tx: &mut rune::Tx) -> bool {
        let changed = app.drain_with(clock, tx);
        app.tick_notifications(clock, tx) || changed
    }
}
#[cfg(feature = "standalone")]
pub mod astryx;
#[cfg(all(feature = "standalone", test))]
mod extension_tests {
    include!("extensions_tests.rs");
}
#[cfg(feature = "standalone")]
pub mod fixtures;
#[cfg(feature = "standalone")]
mod package_picker;
#[cfg(all(feature = "standalone", test))]
mod store_tests {
    use crate::store::*;
    include!("store_tests.rs");
}
#[cfg(feature = "standalone")]
pub mod ui;
#[cfg(feature = "standalone")]
pub use astryx::icons;
#[cfg(feature = "standalone")]
pub use test_support::{on_key, poll};
#[cfg(feature = "standalone")]
pub const MIN_WINDOW_SIZE: (f32, f32) = ui::MIN_WINDOW_SIZE;
#[cfg(feature = "standalone")]
mod updates;
#[cfg(all(feature = "standalone", windows))]
pub mod window;

/// Flacora's icon, shared by the standalone window and integrations.
#[cfg(feature = "standalone")]
pub const LOGO: &[u8] = include_bytes!("../assets/appicon.png");
