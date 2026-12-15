//! Where the window was and how big: restored at launch, saved when it moves.
//! Lives in the same state database as the open tabs, under its own row so
//! it can be read before any window exists.

use gpui_kit::{App, Bounds, WindowBounds, point, px, size};
use nexql_state::{StateStore, WorkspaceLayout};
use serde::{Deserialize, Serialize};

const ID: &str = "window";
const MIN_W: f32 = 640.;
const MIN_H: f32 = 400.;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    maximized: bool,
    fullscreen: bool,
}

impl SavedWindow {
    pub fn from_bounds(bounds: WindowBounds) -> Self {
        let (maximized, fullscreen, b) = match bounds {
            WindowBounds::Windowed(b) => (false, false, b),
            WindowBounds::Maximized(b) => (true, false, b),
            WindowBounds::Fullscreen(b) => (false, true, b),
        };
        Self {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            w: f32::from(b.size.width),
            h: f32::from(b.size.height),
            maximized,
            fullscreen,
        }
    }

    fn sane(&self) -> bool {
        [self.x, self.y, self.w, self.h]
            .iter()
            .all(|v| v.is_finite())
            && self.w >= MIN_W
            && self.h >= MIN_H
    }

    /// The saved window, unless it would open off every screen (a monitor was
    /// unplugged): then the size is kept and the position is the default.
    pub fn to_options(self, cx: &App) -> WindowBounds {
        let bounds = Bounds::new(point(px(self.x), px(self.y)), size(px(self.w), px(self.h)));
        let visible = cx
            .displays()
            .iter()
            .any(|d| d.bounds().contains(&bounds.origin));
        let bounds = if visible {
            bounds
        } else {
            Bounds::centered(None, bounds.size, cx)
        };
        if self.fullscreen {
            WindowBounds::Fullscreen(bounds)
        } else if self.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }
}

pub fn load(store: &StateStore) -> Option<SavedWindow> {
    let row = store.load_workspace(ID).ok().flatten()?;
    serde_json::from_str::<SavedWindow>(&row.layout_json)
        .ok()
        .filter(SavedWindow::sane)
}

pub fn save(store: &StateStore, window: &SavedWindow) -> Result<(), String> {
    let layout_json = serde_json::to_string(window).map_err(|e| e.to_string())?;
    store
        .save_workspace(&WorkspaceLayout {
            id: ID.into(),
            layout_json,
            updated_at: chrono::Utc::now().timestamp(),
        })
        .map_err(|e| e.to_string())
}
