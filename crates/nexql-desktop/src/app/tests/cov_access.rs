//! What a screen reader is told, and getting around with the keyboard.

use super::*;
use crate::app::focus_areas::Area;
use crate::palette::PaletteAction;
use gpui_kit::{Focusable as _, px};
use serde_json::Value;

/// The window as assistive technology sees it: one entry per element, with its
/// role, name, value and what can be done with it.
pub(super) fn heard(cx: &mut VisualTestContext) -> Vec<Value> {
    cx.simulate_accessibility_activation();
    draw(cx);
    draw(cx);
    let text = cx.update(|window, _| window.debug_a11y_tree_json().expect("a tree"));
    let tree: Value = serde_json::from_str(&text).unwrap();
    let nodes = tree["nodes"].as_object().unwrap();
    nodes
        .values()
        .map(|node| {
            let mut said = node["aria"].clone();
            said["at"] = node["source_location"].clone();
            said
        })
        .collect()
}

fn text<'a>(node: &'a Value, key: &str) -> &'a str {
    node[key].as_str().unwrap_or_default()
}

/// Fails for anything that can be pressed or focused and says nothing.
pub(super) fn assert_all_named(nodes: &[Value], screen: &str) {
    let silent: Vec<&Value> = nodes
        .iter()
        .filter(|n| {
            let actions = n["on_action"].to_string();
            actions.contains("Click") || actions.contains("Focus")
        })
        .filter(|n| text(n, "label").trim().is_empty() && text(n, "value").trim().is_empty())
        .filter(|n| !["Window", "ScrollView"].contains(&text(n, "role")))
        .collect();
    assert!(silent.is_empty(), "without a name on {screen}: {silent:#?}");
}

fn says(nodes: &[Value], role: &str, label: &str) -> bool {
    nodes
        .iter()
        .any(|n| text(n, "role") == role && text(n, "label") == label)
}

fn labels(nodes: &[Value]) -> Vec<String> {
    nodes
        .iter()
        .map(|n| format!("{}: {}", text(n, "role"), text(n, "label")))
        .collect()
}

fn default_keys(cx: &mut VisualTestContext) {
    use crate::commands::{KeySet, apply_keymap, default_keymap};
    cx.update(|_, cx| {
        apply_keymap(&default_keymap(KeySet::Ctrl), KeySet::Ctrl, false, cx);
    });
}

#[gpui_kit::test]
fn every_screen_names_what_it_shows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config = "[profiles.local]\nurl = \"postgres://a@127.0.0.1:1/b\"\n";
    let (app, mut cx) = open_app(cx, dir.path(), config, true, store());
    cx.simulate_resize(gpui_kit::size(px(1300.), px(900.)));
    for rail in [
        RailSection::Sql,
        RailSection::Notebooks,
        RailSection::Dashboard,
        RailSection::Erd,
        RailSection::Settings,
    ] {
        app.update(&mut cx, |app, cx| {
            app.active_rail = rail;
            cx.notify();
        });
        let nodes = heard(&mut cx);
        assert_all_named(&nodes, &format!("{:?}", rail as usize));
    }
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Sql;
        cx.notify();
    });
    let nodes = heard(&mut cx);
    let all = labels(&nodes);
    for (role, label) in [("Region", "Explorer"), ("Region", "Editor")] {
        assert!(says(&nodes, role, label), "{label} in {all:#?}");
    }
}

#[gpui_kit::test]
fn f6_goes_around_the_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.sidebar_open = true;
        app.panel_open = true;
        if app.tabs.is_empty() {
            app.perform_action(PaletteAction::NewTab, window, cx);
        }
        app.editor.focus_handle(cx).focus(window, cx);
    });
    default_keys(&mut cx);
    draw(&mut cx);
    let at = |cx: &mut VisualTestContext| {
        draw(cx);
        app.update_in(cx, |app, window, cx| app.area_with_focus(window, cx))
    };
    assert_eq!(at(&mut cx), Some(Area::Main));
    let mut visited = Vec::new();
    for _ in 0..3 {
        cx.simulate_keystrokes("f6");
        visited.push(at(&mut cx).unwrap());
    }
    assert!(visited.contains(&Area::Results), "{visited:?}");
    assert!(visited.contains(&Area::Explorer), "{visited:?}");
    cx.simulate_keystrokes("shift-f6");
    assert_eq!(at(&mut cx), Some(visited[1]), "and back");

    // From a part of the window, Tab reaches the first control in it.
    app.update_in(&mut cx, |app, window, cx| {
        app.editor.focus_handle(cx).focus(window, cx);
    });
    draw(&mut cx);
    cx.simulate_keystrokes("shift-f6");
    assert_eq!(at(&mut cx), Some(Area::Explorer));
    cx.simulate_keystrokes("tab");
    assert_eq!(at(&mut cx), Some(Area::Explorer));
}

#[gpui_kit::test]
fn a_dialog_takes_the_focus_keeps_it_and_gives_it_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.perform_action(PaletteAction::NewTab, window, cx);
        app.editor.focus_handle(cx).focus(window, cx);
    });
    default_keys(&mut cx);
    draw(&mut cx);
    let in_editor = |cx: &mut VisualTestContext| {
        draw(cx);
        app.update_in(cx, |app, window, cx| {
            app.editor.focus_handle(cx).is_focused(window)
        })
    };
    assert!(in_editor(&mut cx));
    app.update_in(&mut cx, |app, _, cx| {
        app.quit_prompt = Some(super::super::quit_guard::QuitKind::CloseWindow);
        cx.notify();
    });
    let nodes = heard(&mut cx);
    assert!(says(&nodes, "Dialog", "Quit and lose unfinished work?"));
    assert_all_named(&nodes, "the question before quitting");
    // Around and around, but never out.
    let inside = |cx: &mut VisualTestContext| {
        app.update_in(cx, |app, window, cx| app.dialog_has_focus(window, cx))
    };
    for _ in 0..5 {
        assert!(inside(&mut cx));
        cx.simulate_keystrokes("tab");
        draw(&mut cx);
    }
    cx.simulate_keystrokes("f6");
    draw(&mut cx);
    assert!(inside(&mut cx));
    cx.simulate_keystrokes("escape");
    assert!(in_editor(&mut cx));
}

#[gpui_kit::test]
fn a_new_message_is_read_out(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update(&mut cx, |app, cx| {
        app.log("20 rows in 3 ms");
        cx.notify();
    });
    let nodes = heard(&mut cx);
    assert!(says(&nodes, "Status", "20 rows in 3 ms"));
}

#[gpui_kit::test]
fn a_click_on_a_button_leaves_the_cursor_in_the_editor(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    app.update_in(&mut cx, |app, window, cx| {
        app.sidebar_open = true;
        app.perform_action(PaletteAction::NewTab, window, cx);
        app.editor.focus_handle(cx).focus(window, cx);
    });
    draw(&mut cx);
    // The heading of the explorer, and the button that hides it.
    for at in [(120., 60.), (255., 60.)] {
        cx.simulate_click(gpui_kit::point(px(at.0), px(at.1)), Default::default());
        draw(&mut cx);
        app.update_in(&mut cx, |app, window, cx| {
            assert!(app.editor.focus_handle(cx).is_focused(window), "{at:?}");
        });
    }
}

#[gpui_kit::test]
fn a_scrolled_page_follows_the_keyboard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (app, mut cx) = open_app(cx, dir.path(), "", true, store());
    cx.simulate_resize(gpui_kit::size(px(1100.), px(420.)));
    app.update(&mut cx, |app, cx| {
        app.active_rail = RailSection::Settings;
        cx.notify();
    });
    draw(&mut cx);
    let at = || f32::from(crate::access::scrolled_by("settings-scroll"));
    assert_eq!(at(), 0.);
    let mut furthest = 0f32;
    // `Tab` starts again at the first control after the last one, which is
    // under the heading of the page.
    let mut then_up_to = f32::MAX;
    for _ in 0..300 {
        cx.simulate_keystrokes("tab");
        draw(&mut cx);
        if at() > furthest {
            furthest = at();
            then_up_to = f32::MAX;
        }
        then_up_to = then_up_to.min(at());
    }
    assert!(furthest > 1000., "stayed at {furthest}");
    assert!(then_up_to < 200., "from {furthest} to {then_up_to}");
}
