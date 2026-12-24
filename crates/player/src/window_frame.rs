//! The window's frame: the system title bar goes (the player draws its own, see
//! [`crate::titlebar`]) while the rest of what the system gives a window stays: the shadow, the
//! animations, snapping and, on Windows 11, rounded corners and the Snap Layouts flyout over the
//! maximise button.
//!
//! On Windows, winit keeps `WS_CAPTION` and `WS_THICKFRAME` on an undecorated window and only
//! takes the frame away in `WM_NCCALCSIZE`, so Win+arrow snapping and the animations keep
//! working; egui-winit asks for the undecorated shadow; a maximised window is fitted to the work
//! area of its monitor, so it neither covers the taskbar nor is cut at the edges. What is left to
//! do here is the corners and Snap Layouts.

use eframe::egui;

/// The window's look: no system title bar on Windows and Linux; on macOS the content goes under
/// a transparent title bar and the traffic lights stay.
pub fn viewport(builder: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if cfg!(target_os = "macos") {
        builder
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
    } else {
        builder.with_decorations(false)
    }
}

/// Called once the window exists. Windows: rounded corners and Snap Layouts.
pub fn install(cc: &eframe::CreationContext<'_>) {
    #[cfg(windows)]
    windows::install(cc);
    #[cfg(not(windows))]
    let _ = cc;
}

/// Where the maximise button is, in physical pixels of the window's client area
/// (`[left, top, right, bottom]`, right and bottom outside), or none. Windows shows its Snap
/// Layouts over it.
pub fn set_maximise_button(rect: Option<[i32; 4]>) {
    #[cfg(windows)]
    windows::set_button(rect);
    #[cfg(not(windows))]
    let _ = rect;
}

/// Whether the pointer is over the maximise button and whether it was clicked since the last
/// call: with Snap Layouts the system takes the pointer there, so egui does not see it.
pub fn maximise_button_state() -> (bool, bool) {
    #[cfg(windows)]
    {
        windows::state()
    }
    #[cfg(not(windows))]
    {
        (false, false)
    }
}

/// Whether the point `(x, y)` (client pixels) is inside `rect`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn hit(rect: [i32; 4], x: i32, y: i32) -> bool {
    let [left, top, right, bottom] = rect;
    x >= left && x < right && y >= top && y < bottom
}

/// The screen point packed in the `lParam` of a mouse message. Both halves are signed: on a
/// monitor left of or above the main one they are negative.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn point_of(lparam: isize) -> (i32, i32) {
    let x = (lparam & 0xffff) as u16 as i16;
    let y = ((lparam >> 16) & 0xffff) as u16 as i16;
    (i32::from(x), i32::from(y))
}

#[cfg(windows)]
mod windows {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    use eframe::egui;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HTMAXBUTTON, IDC_HAND, LoadCursorW, SetCursor, WM_NCDESTROY, WM_NCHITTEST,
        WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE,
        WM_SETCURSOR,
    };

    use super::{hit, point_of};

    const SUBCLASS_ID: usize = 0x524d_5442; // "RMTB"

    static HAS_BUTTON: AtomicBool = AtomicBool::new(false);
    static LEFT: AtomicI32 = AtomicI32::new(0);
    static TOP: AtomicI32 = AtomicI32::new(0);
    static RIGHT: AtomicI32 = AtomicI32::new(0);
    static BOTTOM: AtomicI32 = AtomicI32::new(0);
    static HOVERED: AtomicBool = AtomicBool::new(false);
    static PRESSED: AtomicBool = AtomicBool::new(false);
    static CLICKED: AtomicBool = AtomicBool::new(false);
    static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

    pub fn set_button(rect: Option<[i32; 4]>) {
        match rect {
            Some([left, top, right, bottom]) => {
                LEFT.store(left, Ordering::Relaxed);
                TOP.store(top, Ordering::Relaxed);
                RIGHT.store(right, Ordering::Relaxed);
                BOTTOM.store(bottom, Ordering::Relaxed);
                HAS_BUTTON.store(true, Ordering::Release);
            }
            None => {
                HAS_BUTTON.store(false, Ordering::Release);
                HOVERED.store(false, Ordering::Relaxed);
                PRESSED.store(false, Ordering::Relaxed);
            }
        }
    }

    fn button() -> Option<[i32; 4]> {
        HAS_BUTTON.load(Ordering::Acquire).then(|| {
            [
                LEFT.load(Ordering::Relaxed),
                TOP.load(Ordering::Relaxed),
                RIGHT.load(Ordering::Relaxed),
                BOTTOM.load(Ordering::Relaxed),
            ]
        })
    }

    pub fn state() -> (bool, bool) {
        (
            HOVERED.load(Ordering::Relaxed),
            CLICKED.swap(false, Ordering::Relaxed),
        )
    }

    fn repaint() {
        if let Some(ctx) = CONTEXT.get() {
            ctx.request_repaint();
        }
    }

    fn hwnd_of(cc: &eframe::CreationContext<'_>) -> Option<HWND> {
        use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
        match cc.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
            _ => None,
        }
    }

    pub fn install(cc: &eframe::CreationContext<'_>) {
        let Some(hwnd) = hwnd_of(cc) else {
            log::warn!("window frame: no window handle; plain corners, no Snap Layouts");
            return;
        };
        let _ = CONTEXT.set(cc.egui_ctx.clone());

        let corners = DWMWCP_ROUND;
        // SAFETY: `hwnd` is the live window of `cc`; the attribute is read from a local of the
        // size given, during the call only.
        let result = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const corners).cast(),
                std::mem::size_of_val(&corners) as u32,
            )
        };
        // Fails before Windows 11, where corners are square anyway.
        if result != 0 {
            log::warn!("window frame: rounded corners not set (error {result:#x})");
        }

        // SAFETY: `hwnd` is the live window of `cc`, on this (its own) thread; `subclass` is a
        // plain function that lives for the whole program and removes itself on WM_NCDESTROY.
        let installed = unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, 0) };
        if installed == 0 {
            log::warn!("window frame: window not subclassed; no Snap Layouts on maximise");
        }
    }

    fn word(value: usize) -> u32 {
        (value & 0xffff) as u32
    }

    /// Answers HTMAXBUTTON over the maximise button so Windows shows Snap Layouts there; the
    /// pointer is then non-client, so its hover and click are passed on through the atomics.
    unsafe extern "system" fn subclass(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        // SAFETY: called by the system with the arguments of a message of `hwnd`.
        let default = || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        match message {
            WM_NCHITTEST => {
                if let Some(rect) = button() {
                    let (x, y) = point_of(lparam);
                    let mut point = POINT { x, y };
                    // SAFETY: `hwnd` is live during its own message; `point` is a local.
                    if unsafe { ScreenToClient(hwnd, &mut point) } != 0
                        && hit(rect, point.x, point.y)
                    {
                        return HTMAXBUTTON as LRESULT;
                    }
                }
                default()
            }
            WM_SETCURSOR if word(lparam as usize) == HTMAXBUTTON => {
                // The pointing hand, as on every other button of the player.
                // SAFETY: a shared system cursor; nothing is freed.
                unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND)) };
                1
            }
            WM_NCMOUSEMOVE => {
                if wparam as u32 == HTMAXBUTTON {
                    if !HOVERED.swap(true, Ordering::Relaxed) {
                        let mut track = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE | TME_NONCLIENT,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: `track` is a filled local; `hwnd` is live.
                        unsafe { TrackMouseEvent(&mut track) };
                        repaint();
                    }
                    0
                } else {
                    leave();
                    default()
                }
            }
            WM_NCMOUSELEAVE => {
                leave();
                default()
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam as u32 == HTMAXBUTTON => {
                // Kept from the system, which would act on a press; the click is on release.
                PRESSED.store(true, Ordering::Relaxed);
                repaint();
                0
            }
            WM_NCLBUTTONUP if wparam as u32 == HTMAXBUTTON => {
                if PRESSED.swap(false, Ordering::Relaxed) {
                    CLICKED.store(true, Ordering::Relaxed);
                    repaint();
                }
                0
            }
            WM_NCDESTROY => {
                // SAFETY: the same window, function and id as at install.
                unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) };
                default()
            }
            _ => default(),
        }
    }

    fn leave() {
        PRESSED.store(false, Ordering::Relaxed);
        if HOVERED.swap(false, Ordering::Relaxed) {
            repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lparam(x: i16, y: i16) -> isize {
        ((i32::from(y as u16) << 16) | i32::from(x as u16)) as isize
    }

    #[test]
    fn hit_is_inside_left_top_and_outside_right_bottom() {
        let rect = [100, 6, 146, 40];
        assert!(hit(rect, 100, 6));
        assert!(hit(rect, 145, 39));
        assert!(!hit(rect, 146, 20));
        assert!(!hit(rect, 120, 40));
        assert!(!hit(rect, 99, 20));
    }

    #[test]
    fn point_of_reads_positive_coordinates() {
        assert_eq!(point_of(lparam(1200, 30)), (1200, 30));
    }

    #[test]
    fn point_of_reads_negative_coordinates_of_a_monitor_on_the_left() {
        assert_eq!(point_of(lparam(-1800, 25)), (-1800, 25));
        assert_eq!(point_of(lparam(-5, -300)), (-5, -300));
    }

    #[test]
    fn point_of_ignores_high_bits_of_a_wide_lparam() {
        let wide = lparam(-20, -40) | (0x7fff_0000_0000_i64 as isize);
        assert_eq!(point_of(wide), (-20, -40));
    }
}
