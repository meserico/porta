//! Window shadow on Linux (X11 and XWayland). Window managers draw none around a window without
//! decorations, so Porta draws it in a transparent margin and declares that margin, as GTK does.
use crate::MainWindow;
use slint::ComponentHandle;
use slint::winit_030::{WinitWindowAccessor, winit};
use std::cell::Cell;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ClipOrdering, ConnectionExt as _, PropMode, Rectangle};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Room for the shadow, in logical pixels.
const MARGIN: f32 = 32.0;
/// Part of the margin that reacts to the mouse, to resize the window. Clicks beyond it pass through.
const GRIP: f32 = 8.0;

pub struct Shadow {
    x11: RustConnection,
    frame_extents: u32,
    /// Margin and size (physical pixels) declared last.
    declared: Cell<(u32, u32, u32)>,
    /// Whether the initial size was settled.
    sized: Cell<bool>,
}

impl Shadow {
    /// None where a transparent margin would not work: without X11 or without a compositor.
    pub fn new(ui: &MainWindow) -> Option<Self> {
        let (x11, screen) = x11rb::connect(None).ok()?;
        let atom = |name: String| Some(x11.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom);
        let compositor = atom(format!("_NET_WM_CM_S{screen}"))?;
        if x11.get_selection_owner(compositor).ok()?.reply().ok()?.owner == x11rb::NONE {
            return None;
        }
        let frame_extents = atom("_GTK_FRAME_EXTENTS".into())?;
        ui.set_own_shadow(true);
        ui.set_frame(MARGIN);
        Some(Self { x11, frame_extents, declared: Cell::default(), sized: Cell::new(false) })
    }

    /// Follows the state of the window: a maximized one has no margin.
    pub fn update(&self, ui: &MainWindow) {
        let state = ui.window().with_winit_window(|w| {
            let id = match w.window_handle().ok()?.as_raw() {
                RawWindowHandle::Xlib(h) => h.window as u32,
                RawWindowHandle::Xcb(h) => h.window.get(),
                _ => return None,
            };
            Some((id, w.is_maximized() || w.fullscreen().is_some(), w.inner_size(), w.scale_factor() as f32))
        });
        let Some(Some((window, filled, size, scale))) = state else { return };
        let frame = if filled { 0.0 } else { MARGIN };
        if ui.get_frame() != frame {
            ui.set_frame(frame);
        }
        let margin = (frame * scale).round() as u32;
        if self.declared.replace((margin, size.width, size.height)) == (margin, size.width, size.height) {
            return;
        }
        let edge = margin.saturating_sub((GRIP * scale) as u32);
        let input = Rectangle {
            x: edge as i16,
            y: edge as i16,
            width: size.width.saturating_sub(2 * edge) as u16,
            height: size.height.saturating_sub(2 * edge) as u16,
        };
        let _ = self.x11.change_property32(PropMode::REPLACE, window, self.frame_extents, AtomEnum::CARDINAL, &[margin; 4]);
        let _ = self.x11.shape_rectangles(shape::SO::SET, shape::SK::INPUT, ClipOrdering::UNSORTED, window, 0, 0, &[input]);
        let _ = self.x11.flush();
        if !self.sized.replace(true) {
            // The window manager may grow the window by the margins it just learned about.
            let ui = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
                if let Some(ui) = ui.upgrade().filter(|ui| ui.get_frame() > 0.0) {
                    ui.window().set_size(slint::LogicalSize::new(1240.0 + 2.0 * MARGIN, 780.0 + 2.0 * MARGIN));
                }
            });
        }
    }
}
