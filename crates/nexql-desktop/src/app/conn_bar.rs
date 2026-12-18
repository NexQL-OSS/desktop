//! How the open connections look: their colours, and the picker above the editor and the notebook.

use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::{
    Anchor, AnyElement, Context, Hsla, IntoElement as _, ParentElement as _, Styled as _, div, hsla,
};

use super::NexqlDesktopApp;
use super::conn_workspace::WorkspaceKey;
use super::ui::TextScale as _;

/// Hues told apart at a glance. Red is kept for production.
const HUES: [f32; 7] = [210., 265., 175., 320., 45., 95., 240.];

impl NexqlDesktopApp {
    /// The same colour for a connection every time.
    pub(super) fn connection_color(&self, key: &WorkspaceKey) -> Hsla {
        let Some(profile) = &key.profile else {
            return self.c(self.palette.fg_muted);
        };
        if self
            .profile_envs
            .get(profile)
            .is_some_and(|e| e == "production")
        {
            return self.c(self.palette.err);
        }
        let hash = key
            .label()
            .bytes()
            .fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
        hsla(HUES[hash % HUES.len()] / 360., 0.65, 0.6, 1.)
    }

    /// Which database the open tab, or the notebook, runs on; picking
    /// another moves it there.
    pub(super) fn render_connection_picker(
        &self,
        id: &'static str,
        notebook: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bound = if notebook {
            self.notebook_conn.clone()
        } else {
            self.tabs.get(self.active_tab).and_then(|t| t.conn.clone())
        }
        .unwrap_or_else(|| self.ws.key());
        let choices: Vec<(WorkspaceKey, String)> = self
            .open_connections()
            .into_iter()
            .map(|ws| (ws.key(), self.target_name(&ws.key())))
            .collect();
        let color = self.connection_color(&bound);
        let weak = cx.weak_entity();
        let button = Button::new(id)
            .ghost()
            .small()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(div().size(zpx(8.)).rounded(zpx(4.)).bg(color))
                    .child(div().text_small().child(self.target_name(&bound)))
                    .child(Icon::new(LucideIcon::ChevronDown).size(zpx(12.))),
            )
            .tooltip("The database this runs on")
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for (key, name) in &choices {
                    let weak = weak.clone();
                    let target = key.clone();
                    menu = menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(*key == bound)
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |app, cx| {
                                    app.move_to_connection(notebook, target.clone(), window, cx)
                                });
                            }),
                    );
                }
                menu
            });
        button.into_any_element()
    }
}
