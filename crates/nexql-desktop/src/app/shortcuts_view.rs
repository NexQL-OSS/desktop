//! The keyboard shortcuts window: find a command by name or by its keys,
//! record a new shortcut, and have it work at once.

use crate::access::FollowsFocus as _;
use crate::kit::{tpx, zpx};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Context, Focusable as _, FontWeight, InteractiveElement as _, IntoElement, Keystroke,
    ParentElement as _, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, relative,
};

use super::NexqlDesktopApp;
use super::ui::{Btn, CARD_RADIUS, RADIUS, TextScale as _};
use crate::commands::{
    self, COMMANDS, Command, KeySet, apply_keymap, clash, conflicts, default_keys, extra_keys,
    is_stroke, mod_name, pretty_keys, primary_held, stroke_text,
};
use crate::settings::{load_keymap, set_keymap_entries};

/// Built-in VS Code editor & tab shortcuts (not stored in `keymap.json`).
const EDITOR_SHORTCUTS: &[(&str, &str, &str)] = &[
    (
        "Accept autocomplete",
        "Insert the highlighted SQL completion",
        "tab",
    ),
    (
        "Select word / next occurrence",
        "Select word at caret, then add next match",
        "ctrl-d",
    ),
    (
        "Select all occurrences",
        "Multi-cursor select every match in buffer",
        "ctrl-shift-l",
    ),
    (
        "Move line up / down",
        "Move current or selected lines up or down",
        "alt-up",
    ),
    (
        "Duplicate line up / down",
        "Copy current or selected lines above or below",
        "shift-alt-down",
    ),
    (
        "Add cursor above / below",
        "Place an extra caret on the adjacent line",
        "ctrl-shift-up",
    ),
    (
        "Toggle block comment",
        "Wrap or unwrap selection in /* ... */",
        "shift-alt-a",
    ),
    (
        "Transform to uppercase / lowercase",
        "Change case of selection or word at caret",
        "shift-alt-u",
    ),
    (
        "Sort / deduplicate lines",
        "Sort selected lines (Shift+Alt+D also deduplicates)",
        "shift-alt-s",
    ),
    (
        "Paste as SQL IN (...) list",
        "Format clipboard lines/CSV as ('a', 'b') or (1, 2)",
        "shift-alt-v",
    ),
    (
        "Expand / shrink selection",
        "Grow or shrink selection by word, parens, statement",
        "shift-alt-right",
    ),
    (
        "Jump to matching bracket",
        "Jump between matching (), [] or {}",
        "ctrl-shift-\\",
    ),
    (
        "Jump to SQL tab 1–9",
        "Switch directly to tab 1–8, or last tab with 9",
        "ctrl-1",
    ),
    (
        "Smart Home",
        "Toggle caret between first non-whitespace and column 0",
        "home",
    ),
    (
        "Surround selection",
        "Type ' \" ` ( [ or { to wrap selected text",
        "'",
    ),
];

/// A chord is two strokes; a third starts over.
const MAX_STROKES: usize = 2;

#[derive(Default)]
pub(super) struct ShortcutsUi {
    pub open: bool,
    /// The command whose new shortcut is being pressed.
    recording: Option<&'static str>,
    /// What has been pressed so far, for recording or for searching by keys.
    strokes: Vec<String>,
    /// The search box takes keys instead of text.
    by_keys: bool,
    selected: usize,
    /// The result of the last change, and whether it went wrong.
    note: Option<(String, bool)>,
    scroll: ScrollHandle,
}

impl ShortcutsUi {
    /// The list changed: back to its first row.
    pub fn reselect(&mut self) {
        self.selected = 0;
    }
}

/// Why `keys` should not be a shortcut, if so. Plain characters are refused:
/// binding one would make it impossible to type.
fn unusable(keys: &[String], mac: bool) -> Option<String> {
    let first = keys.first()?;
    let has_modifier = ["ctrl-", "alt-", "super-"]
        .iter()
        .any(|m| first.contains(m));
    let key = first.trim_start_matches("shift-");
    let is_function =
        key.len() > 1 && key.starts_with('f') && key[1..].bytes().all(|b| b.is_ascii_digit());
    (!has_modifier && !is_function).then(|| {
        let name = mod_name(mac);
        format!("Start with {name}, Alt or a function key, so typing still works.")
    })
}

impl NexqlDesktopApp {
    /// The shortcut of a command, ready to show.
    pub(super) fn keys_for(&self, id: &str) -> Option<String> {
        self.keymap
            .get(id)
            .filter(|keys| !keys.is_empty())
            .map(|keys| self.pretty(keys))
    }

    /// `keys` as this machine names them.
    pub(super) fn pretty(&self, keys: &str) -> String {
        pretty_keys(keys, self.mac)
    }

    /// The default shortcuts in force.
    pub(super) fn key_set(&self) -> KeySet {
        self.env.settings.key_set_on(self.mac)
    }

    /// What the main modifier of this machine is called.
    pub(super) fn mod_name(&self) -> &'static str {
        mod_name(self.mac)
    }

    /// Reads the keymap again, for a changed key set, and binds it.
    pub(super) fn rebind_keys(&mut self, cx: &mut Context<Self>) {
        let problems = self.reload_keymap(cx);
        let more = apply_keymap(&self.keymap, self.key_set(), self.mac, cx);
        for problem in problems.into_iter().chain(more) {
            self.log(problem);
        }
        cx.notify();
    }

    /// Takes `keymap.json` over the defaults in force, without binding.
    pub(super) fn reload_keymap(&mut self, cx: &gpui_kit::App) -> Vec<String> {
        let path = self.env.config_dir.join("keymap.json");
        let (keymap, problems) = load_keymap(&path, self.key_set(), |k| is_stroke(k, cx));
        self.keymap = keymap;
        problems
    }

    /// A tooltip with the command's current shortcut after it.
    pub(super) fn tip(&self, label: &str, id: &str) -> gpui_kit::SharedString {
        match self.keys_for(id) {
            Some(keys) => format!("{label} ({keys})").into(),
            None => label.to_string().into(),
        }
    }

    pub(super) fn open_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.shortcuts = ShortcutsUi {
            open: true,
            ..Default::default()
        };
        self.shortcuts_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn close_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts = ShortcutsUi::default();
        self.editor.update(cx, |editor, cx| {
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn shortcut_matches(&self, cx: &gpui_kit::App) -> Vec<&'static Command> {
        let pressed = self.shortcuts.strokes.join(" ");
        let text = self
            .shortcuts_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let extra = extra_keys(&self.keymap, self.key_set());
        COMMANDS
            .iter()
            .filter(|c| {
                let keys = self.keymap.get(c.id).map_or("", String::as_str);
                if self.shortcuts.by_keys {
                    return pressed.is_empty()
                        || clash(keys, &pressed)
                        || extra
                            .iter()
                            .any(|(id, more)| *id == c.id && clash(more, &pressed));
                }
                // Every word somewhere: "panel ctrl" finds what you expect.
                let hay = format!(
                    "{} {} {} {}",
                    c.label,
                    c.about,
                    c.group.label(),
                    self.pretty(keys)
                )
                .to_ascii_lowercase();
                text.split_whitespace().all(|word| hay.contains(word))
            })
            .collect()
    }

    /// Takes the keys the window needs before anything else sees them, so
    /// that pressing a shortcut records it instead of running it. Returns
    /// whether the key was used.
    pub(super) fn shortcuts_keystroke(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.shortcuts.open || self.palette_open {
            return false;
        }
        let plain = !key.modifiers.modified();
        let name = key.key.as_str();
        if let Some(id) = self.shortcuts.recording {
            match name {
                "escape" if plain => self.stop_recording(),
                "enter" if plain => self.save_recording(id, cx),
                _ => self.push_stroke(key),
            }
        } else if plain && name == "escape" {
            if self.shortcuts.by_keys {
                self.shortcuts.by_keys = false;
                self.shortcuts.strokes.clear();
            } else {
                self.close_shortcuts(window, cx);
            }
        } else if plain && matches!(name, "up" | "down") {
            let count = self.shortcut_matches(cx).len();
            if count > 0 {
                let step = if name == "up" { count - 1 } else { 1 };
                self.shortcuts.selected = (self.shortcuts.selected + step) % count;
                self.shortcuts
                    .scroll
                    .scroll_to_item(self.shortcuts.selected);
            }
        } else if plain && name == "enter" {
            let found = self.shortcut_matches(cx);
            if let Some(c) = found.get(self.shortcuts.selected) {
                self.start_recording(c.id);
            }
        } else if self.shortcuts.by_keys {
            self.push_stroke(key);
            self.shortcuts.selected = 0;
        } else {
            // Text goes to the search box. A shortcut would act on the
            // window behind this one, so it does nothing here.
            let m = &key.modifiers;
            let editing =
                primary_held(m, self.mac) && matches!(name, "a" | "c" | "v" | "x" | "z" | "y");
            let is_ours = {
                let stroke = stroke_text(key);
                let extra = extra_keys(&self.keymap, self.key_set());
                self.keymap
                    .values()
                    .map(String::as_str)
                    .chain(extra.into_iter().map(|(_, keys)| keys))
                    .any(|keys| clash(keys, &stroke))
            };
            return is_ours && !editing;
        }
        cx.notify();
        true
    }

    /// Switches the search box between text and pressed keys.
    pub(super) fn search_shortcuts_by_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_recording();
        self.shortcuts.by_keys = !self.shortcuts.by_keys;
        self.shortcuts.selected = 0;
        self.shortcuts_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn push_stroke(&mut self, key: &Keystroke) {
        // A modifier on its own is not a stroke yet.
        if matches!(
            key.key.as_str(),
            "" | "shift" | "control" | "ctrl" | "alt" | "platform" | "super" | "function"
        ) {
            return;
        }
        if self.shortcuts.strokes.len() >= MAX_STROKES {
            self.shortcuts.strokes.clear();
        }
        self.shortcuts.strokes.push(stroke_text(key));
        self.shortcuts.note = None;
    }

    pub(super) fn start_recording(&mut self, id: &'static str) {
        self.shortcuts.by_keys = false;
        self.shortcuts.recording = Some(id);
        self.shortcuts.strokes.clear();
        self.shortcuts.note = None;
    }

    fn stop_recording(&mut self) {
        self.shortcuts.recording = None;
        self.shortcuts.strokes.clear();
        self.shortcuts.note = None;
    }

    /// Keeps what was pressed. Shortcuts that get in its way are removed:
    /// the row said which ones before Enter was pressed.
    fn save_recording(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if self.shortcuts.strokes.is_empty() {
            self.stop_recording();
            return;
        }
        if let Some(why) = unusable(&self.shortcuts.strokes, self.mac) {
            self.shortcuts.strokes.clear();
            self.shortcuts.note = Some((why, true));
            return;
        }
        let keys = self.shortcuts.strokes.join(" ");
        self.set_shortcut(id, &keys, cx);
    }

    /// Binds `keys` (none when empty) to `id`, saves and applies it.
    pub(super) fn set_shortcut(&mut self, id: &'static str, keys: &str, cx: &mut Context<Self>) {
        if let Some(bad) = keys.split_whitespace().find(|s| !is_stroke(s, cx)) {
            self.shortcuts.note = Some((format!("\"{bad}\" is not a key."), true));
            return;
        }
        let mut changes = vec![(id, keys.to_string())];
        let mut lost = Vec::new();
        for other in conflicts(&self.keymap, id, keys) {
            changes.push((other.id, String::new()));
            lost.push(other.label);
        }
        let label = commands::find(id).map_or(id, |c| c.label);
        let mut note = if keys.is_empty() {
            format!("{label} has no shortcut now.")
        } else {
            format!("{label} is now {}.", self.pretty(keys))
        };
        if !lost.is_empty() {
            note.push_str(&format!(" Removed from: {}.", lost.join(", ")));
        }
        self.save_shortcuts(changes, note, cx);
    }

    pub(super) fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        let set = self.key_set();
        let changes = COMMANDS
            .iter()
            .map(|c| (c.id, default_keys(c, set)))
            .filter(|(id, keys)| self.keymap.get(id) != Some(keys))
            .collect();
        self.save_shortcuts(changes, "Every shortcut is back to its default.".into(), cx);
    }

    /// Writes the file first: a change that is not saved is not applied.
    fn save_shortcuts(
        &mut self,
        changes: Vec<(&'static str, String)>,
        note: String,
        cx: &mut Context<Self>,
    ) {
        let path = self.env.config_dir.join("keymap.json");
        self.stop_recording();
        match set_keymap_entries(&path, &changes) {
            Ok(()) => {
                self.keymap.extend(changes);
                let problems = apply_keymap(&self.keymap, self.key_set(), self.mac, cx);
                self.publish(super::windows::Change::Keymap(self.keymap.clone()));
                self.shortcuts.note = Some(match problems.first() {
                    None => (note, false),
                    Some(why) => (why.clone(), true),
                });
            }
            Err(why) => {
                self.shortcuts.note = Some((format!("Could not save keymap.json: {why}"), true));
            }
        }
        cx.notify();
    }

    fn shortcut_row(
        &self,
        idx: usize,
        command: &'static Command,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let id = command.id;
        let recording = self.shortcuts.recording == Some(id);
        let current = self.keymap.get(id).map_or("", String::as_str);
        let default = default_keys(command, self.key_set());
        let custom = current != default;
        let selected = idx == self.shortcuts.selected;
        let pressed = self.shortcuts.strokes.join(" ");
        let taken = if recording && !pressed.is_empty() {
            conflicts(&self.keymap, id, &pressed)
        } else {
            Vec::new()
        };
        let hover = self.hover_bg();

        let about = if recording {
            match taken.as_slice() {
                [] => self.muted("Press the keys, then Enter. Esc cancels."),
                [other] => self
                    .muted(format!("{} uses this. Enter moves it here.", other.label))
                    .text_color(self.c(self.palette.warn)),
                all => self
                    .muted(format!(
                        "{} shortcuts start with this. Enter removes them all; press a second key to keep them.",
                        all.len()
                    ))
                    .text_color(self.c(self.palette.warn)),
            }
        } else {
            self.muted(command.about)
        };
        let keys = if recording {
            div()
                .px_2()
                .h(zpx(24.))
                .flex()
                .items_center()
                .rounded(zpx(RADIUS))
                .border_1()
                .border_color(self.c(self.palette.accent))
                .text_small()
                .child(if pressed.is_empty() {
                    "Press keys…".to_string()
                } else {
                    self.pretty(&pressed)
                })
                .into_any_element()
        } else if current.is_empty() {
            self.muted("None").into_any_element()
        } else {
            let mut chips = h_flex().gap_1().items_center();
            for stroke in current.split_whitespace() {
                chips = chips.child(self.kbd(self.pretty(stroke)));
            }
            chips.into_any_element()
        };

        let mut actions = h_flex().w(zpx(88.)).gap_0p5().justify_end();
        if recording {
            actions = actions
                .child(
                    self.icon_button(("sc-save", idx), LucideIcon::Check, "Save (Enter)", false)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.save_recording(id, cx);
                            cx.notify();
                        })),
                )
                .child(
                    self.icon_button(("sc-cancel", idx), LucideIcon::X, "Cancel (Esc)", false)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.stop_recording();
                            cx.notify();
                        })),
                );
        } else {
            if custom {
                let tip = format!("Reset to {}", self.pretty(&default));
                actions = actions.child(
                    self.icon_button(("sc-reset", idx), LucideIcon::RotateCcw, tip, false)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_shortcut(id, &default, cx);
                            cx.notify();
                        })),
                );
            }
            if !current.is_empty() {
                actions = actions.child(
                    self.icon_button(("sc-clear", idx), LucideIcon::X, "Remove shortcut", false)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_shortcut(id, "", cx);
                            cx.notify();
                        })),
                );
            }
            actions = actions.child(
                self.icon_button(
                    ("sc-edit", idx),
                    LucideIcon::Pencil,
                    "Change shortcut",
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shortcuts.selected = idx;
                    this.start_recording(id);
                    cx.notify();
                })),
            );
        }

        h_flex()
            .id(("sc-row", idx))
            .px_2()
            .py_1()
            .gap_3()
            .items_center()
            .rounded(zpx(RADIUS))
            .when(selected, |el| el.bg(self.selected_bg()))
            .when(!selected, |el| el.hover(move |s| s.bg(hover)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_ui()
                            .child(command.label)
                            .when(custom, |el| {
                                el.child(self.kit().chip("Changed", self.palette.accent))
                            }),
                    )
                    .child(about),
            )
            .child(keys)
            .child(actions)
            .into_any_element()
    }

    pub(super) fn render_shortcuts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = self.c(self.palette.border);
        let matches = self.shortcut_matches(cx);
        let ui = &self.shortcuts;
        let set = self.key_set();
        let changed = COMMANDS
            .iter()
            .any(|c| self.keymap.get(c.id) != Some(&default_keys(c, set)));

        // One child per row, so the scroll handle can find a row by index.
        let mut list = v_flex()
            .id("shortcuts-list")
            .flex_1()
            .min_h_0()
            .p_2()
            .overflow_y_scroll()
            .track_scroll(&ui.scroll)
            .follows_focus(&ui.scroll);
        let mut group = None;
        for (idx, command) in matches.iter().enumerate() {
            let heading = (group != Some(command.group)).then(|| {
                group = Some(command.group);
                div()
                    .px_2()
                    .pt_3()
                    .pb_1()
                    .text_small()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(self.c(self.palette.accent))
                    .child(command.group.label())
            });
            list = list.child(
                v_flex()
                    .flex_shrink_0()
                    .children(heading)
                    .child(self.shortcut_row(idx, command, cx)),
            );
        }
        if matches.is_empty() {
            list = list.child(div().p_4().child(self.muted(if ui.by_keys {
                "Nothing uses these keys."
            } else {
                "No command matches."
            })));
        }
        if !ui.by_keys {
            let query = self
                .shortcuts_input
                .read(cx)
                .value()
                .trim()
                .to_ascii_lowercase();
            let builtins: Vec<&(&str, &str, &str)> = EDITOR_SHORTCUTS
                .iter()
                .filter(|(label, about, keys)| {
                    query.is_empty()
                        || label.to_ascii_lowercase().contains(&query)
                        || about.to_ascii_lowercase().contains(&query)
                        || keys.to_ascii_lowercase().contains(&query)
                })
                .collect();
            if !builtins.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .pt_3()
                        .pb_1()
                        .text_small()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(self.c(self.palette.accent))
                        .child("Built-in editor & tab shortcuts"),
                );
                for (label, about, keys) in builtins {
                    list = list.child(
                        h_flex()
                            .flex_shrink_0()
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .rounded(zpx(RADIUS))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_ui().child(*label))
                                    .child(self.muted(*about)),
                            )
                            .child(self.kbd(self.pretty(keys))),
                    );
                }
            }
        }

        let search = if ui.by_keys && ui.recording.is_none() {
            h_flex()
                .flex_1()
                .h(zpx(28.))
                .gap_2()
                .items_center()
                .child(
                    Icon::new(LucideIcon::Keyboard)
                        .size(zpx(16.))
                        .text_color(self.c(self.palette.accent)),
                )
                .child(if ui.strokes.is_empty() {
                    self.muted("Press a shortcut to see what it does…")
                } else {
                    self.kbd(self.pretty(&ui.strokes.join(" ")))
                })
                .into_any_element()
        } else {
            h_flex()
                .flex_1()
                .gap_2()
                .items_center()
                .child(
                    Icon::new(LucideIcon::Search)
                        .size(zpx(16.))
                        .text_color(self.c(self.palette.fg_muted)),
                )
                .child(
                    div().flex_1().child(
                        Input::new(&self.shortcuts_input)
                            .aria_label("Search shortcuts")
                            .appearance(false)
                            .small(),
                    ),
                )
                .into_any_element()
        };

        self.kit()
            .modal_backdrop("shortcuts-backdrop")
            .flex()
            .justify_center()
            .items_center()
            .on_click(cx.listener(|this, _, window, cx| this.close_shortcuts(window, cx)))
            .child(
                v_flex()
                    .id("shortcuts-box")
                    .key_context("ShortcutsWindow")
                    .w(zpx(760.))
                    .max_w(relative(0.94))
                    .h(zpx(680.))
                    .max_h(relative(0.9))
                    .bg(self.c(self.palette.bg1))
                    .rounded(zpx(CARD_RADIUS + 4.))
                    .border_1()
                    .border_color(self.ca(self.palette.fg0, 0.1))
                    .shadow_lg()
                    .overflow_hidden()
                    // Clicks inside must not close the window.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_4()
                            .pt_3()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(tpx(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Keyboard shortcuts"),
                            )
                            .child(
                                self.icon_button("sc-close", LucideIcon::X, "Close (Esc)", false)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_shortcuts(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_4()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(border)
                            .child(search)
                            .child(
                                self.icon_label_button(
                                    "sc-by-keys",
                                    LucideIcon::Keyboard,
                                    "Search by keys",
                                    if ui.by_keys { Btn::Active } else { Btn::Normal },
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.search_shortcuts_by_keys(window, cx),
                                )),
                            ),
                    )
                    .child(list)
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .min_h(zpx(40.))
                            .px_4()
                            .py_1p5()
                            .gap_3()
                            .items_center()
                            .border_t_1()
                            .border_color(border)
                            .bg(self.c(self.palette.bg0))
                            .child(div().flex_1().min_w_0().child(match &ui.note {
                                Some((note, bad)) => {
                                    let color = if *bad {
                                        self.palette.err
                                    } else {
                                        self.palette.ok
                                    };
                                    self.muted(note.clone()).text_color(self.c(color))
                                }
                                None => self.muted(
                                    "↑↓ choose · Enter change · Esc close · Changes apply at once",
                                ),
                            }))
                            .when(changed, |el| {
                                el.child(
                                    self.button("sc-reset-all", "Reset all", Btn::Normal)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.reset_all_shortcuts(cx)
                                        })),
                                )
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::unusable;

    #[test]
    fn typing_keys_cannot_become_shortcuts() {
        let bad = |keys: &str| {
            let keys: Vec<String> = keys.split(' ').map(str::to_string).collect();
            unusable(&keys, false).is_some()
        };
        assert!(bad("a"));
        assert!(bad("shift-a"));
        assert!(bad("f"));
        assert!(!bad("f5"));
        assert!(!bad("shift-f5"));
        assert!(!bad("ctrl-g d"));
        assert!(!bad("alt-1"));
    }
}
