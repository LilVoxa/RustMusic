//! RustMusic, the desktop music player: start it, choose your music folder, see your albums and
//! play them. It uses the shared `rustmusic-core` library directly (scanning, tags, grouping,
//! covers and the online client). The same program also runs the HTTP server, `rustmusic
//! --server` (the `rustmusic-server` library), so that a release is one file per system.
//!
//! The Flacora download center is the sibling `Flacora` source tree: set its path in the
//! workspace dependency when building from another checkout. It shares Flacora's extension
//! packages, settings and download history; downloaded audio can play without leaving the page.
//!
//! The binary (`src/main.rs`) calls [`run`]; tests build a [`PlayerApp`] on their own context
//! with a fake audio output.

#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic
    )
)]

pub mod app;
pub mod audio;
pub mod bar;
#[cfg(windows)]
pub mod console;
pub mod cover_store;
pub mod covers;
pub mod discord;
pub mod fixture;
pub mod flacora;
pub mod flacora_setup;
pub mod folder_picker;
pub mod formats;
pub mod glass;
pub mod history;
pub mod home;
pub mod layout;
pub mod library_cache;
pub mod licences;
pub mod loader;
pub mod media;
pub mod pages;
pub mod playback;
pub mod queue;
pub mod selftest;
pub mod session;
pub mod settings;
pub mod sidebar;
pub mod sound;
pub mod tabs;
pub mod testing;
pub mod theme;
pub mod titlebar;
pub mod update;
pub mod views;
pub mod watcher;
pub mod widgets;
pub mod window_frame;
#[cfg(windows)]
pub mod windows_shell;

use std::process::ExitCode;
use std::sync::Arc;

use eframe::{egui, egui_wgpu, wgpu};

pub use app::{AppOptions, Page, PlayerApp};
use settings::AppPaths;

/// The window settings: title, size, icon, and where its size and position are kept between
/// runs (`paths.window_file`, written by eframe; nothing is kept without one).
pub fn native_options(paths: &AppPaths) -> eframe::NativeOptions {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("RustMusic")
        .with_app_id("rustmusic")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([900.0, 600.0]);
    if let Some(icon) = app::window_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    eframe::NativeOptions {
        viewport: window_frame::viewport(viewport),
        persist_window: paths.window_file.is_some(),
        persistence_path: paths.window_file.clone(),
        wgpu_options: graphics_options(),
        ..Default::default()
    }
}

/// How the graphics card is used: one driver instead of every one installed (each keeps tens
/// of megabytes), the card that uses the least power where there are two, and small blocks of
/// memory instead of the 64 to 256 MB that wgpu reserves for games.
///
/// `WGPU_BACKEND` and `WGPU_POWER_PREF` choose others, as everywhere with wgpu.
fn graphics_options() -> egui_wgpu::WgpuConfiguration {
    let mut options = egui_wgpu::WgpuConfiguration::default()
        .with_surface_config(egui_wgpu::SurfaceConfig::LOW_LATENCY);
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup {
        if wgpu::Backends::from_env().is_none()
            && let Some(backend) = usable_backend()
        {
            setup.instance_descriptor.backends = backend;
        }
        setup.power_preference =
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::LowPower);
        let describe = Arc::clone(&setup.device_descriptor);
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut device = describe(adapter);
            device.memory_hints = wgpu::MemoryHints::MemoryUsage;
            // Its clock, to see whether it keeps up with the glass.
            device.required_features |= glass::timing::FEATURES & adapter.features();
            device
        });
    }
    options
}

/// The graphics interface to use: the first one that a graphics card answers to; `None` leaves
/// the choice among all of them.
///
/// Vulkan comes first on Windows too: measured on a Radeon RX 6650 XT, the same window takes 80
/// to 90 MB less of the computer's memory than with DirectX 12.
fn usable_backend() -> Option<wgpu::Backends> {
    let candidates: &[wgpu::Backends] = if cfg!(target_os = "macos") {
        &[wgpu::Backends::METAL]
    } else if cfg!(windows) {
        &[wgpu::Backends::VULKAN, wgpu::Backends::DX12]
    } else {
        &[wgpu::Backends::VULKAN]
    };
    candidates.iter().copied().find(|backend| answers(*backend))
}

/// Whether the window is drawn by AMD's driver for Windows (see [`PlayerApp::settle_driver`]).
pub fn driver_needs_settling(cc: &eframe::CreationContext<'_>) -> bool {
    const AMD: u32 = 0x1002;
    let state = cc.wgpu_render_state.as_ref();
    cfg!(windows) && state.is_some_and(|state| state.adapter.get_info().vendor == AMD)
}

/// Whether a graphics card (not a program that imitates one) can be used through `backend`.
fn answers(backend: wgpu::Backends) -> bool {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backend;
    let instance = wgpu::Instance::new(descriptor);
    let adapters = std::pin::pin!(instance.enumerate_adapters(backend));
    // Outside a browser the answer is there at once.
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let std::task::Poll::Ready(adapters) = adapters.poll(&mut context) else {
        return false;
    };
    adapters
        .iter()
        .any(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
}

/// Opens the window and runs the player until it is closed. When "Restart now" closed it after
/// an update, the new program is started once the window loop has returned and the
/// application is gone (on Linux the new copy can then take the media controls' name, which
/// the old one held until then).
///
/// `bundled_extensions` are the extension packages built into the program, which Flacora
/// installs once each.
pub fn run(bundled_extensions: flacora_setup::BundledExtensions) -> ExitCode {
    // What earlier updates left next to the program, removed quietly.
    update::clean_leftovers_in_background();
    let paths = AppPaths::system();
    let window_options = native_options(&paths);
    let restart = update::state::RestartSlot::default();
    let app_restart = Arc::clone(&restart);
    let result = eframe::run_native(
        "RustMusic",
        window_options,
        Box::new(move |cc| {
            glass::install(cc);
            window_frame::install(cc);
            let ctx = cc.egui_ctx.clone();
            let output = audio::RodioOutput::open(Arc::new(move || ctx.request_repaint()));
            let cache = paths.cache_folder().map(std::path::Path::to_path_buf);
            let (media, _line) = media::start_for_window(
                cc,
                cache.as_ref().map(|folder| folder.join("now-playing")),
                cache.as_ref().map(|folder| folder.join("covers")),
            );
            let mut options = AppOptions::new(Box::new(output));
            options.paths = paths;
            options.bundled_extensions = bundled_extensions;
            options.media =
                media.map(|media| Box::new(media) as Box<dyn media::SystemMediaControls>);
            let mut app = PlayerApp::new(&cc.egui_ctx, options);
            app.set_restart_slot(app_restart);
            if driver_needs_settling(cc) {
                app.settle_driver();
            }
            Ok(Box::new(app))
        }),
    );
    let plan = restart
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(plan) = plan
        && let Err(error) = update::restart(&plan)
    {
        log::error!("cannot start {}: {error}", plan.program.display());
        eprintln!(
            "rustmusic: cannot start the new version ({}): {error}",
            plan.program.display()
        );
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("cannot open the window: {error}");
            eprintln!("rustmusic: cannot open the window: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_kept_next_to_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::in_folder(dir.path());
        let options = native_options(&paths);
        assert!(options.persist_window);
        assert_eq!(
            options.persistence_path,
            Some(dir.path().join(settings::WINDOW_FILE))
        );
        let nowhere = native_options(&AppPaths::default());
        assert!(!nowhere.persist_window);
        assert_eq!(nowhere.persistence_path, None);
    }
}
