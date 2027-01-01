//! Find and replace in the SQL editor and the notebook editors: `Ctrl+F`,
//! `Ctrl+H`, `F3` / `Shift+F3`. The editors are not `searchable`, so their
//! own search shortcuts fall through to these commands; [`engine`] does the
//! matching and the matches are drawn as range decorations.

mod engine;

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    Sizable as _, h_flex,
    input::{
        EditorState, Escape, Input, InputEvent, InputState, RangeDecoration,
        RangeDecorationCollection, RangeDecorationStyle, Rope,
    },
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div,
};

use super::ui::TextScale as _;
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::kit::zpx;
use engine::{FindOptions, MATCH_LIMIT};

/// The editor or result grid a find bar searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FindTarget {
    Query,
    NotebookSql,
    NotebookNote,
    NotebookText,
    Results,
}

/// One cell of the results grid a find match landed on, in displayed
/// coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CellMatch {
    pub row: usize,
    pub col: usize,
}

/// Rows read between yields while searching a result.
const RESULT_SLICE_ROWS: usize = 128;

pub(super) struct FindBar {
    pub open: bool,
    pub replace_open: bool,
    pub target: FindTarget,
    pub query: Entity<InputState>,
    pub replacement: Entity<InputState>,
    pub options: FindOptions,
    pub matches: Vec<Range<usize>>,
    /// Cells of the results grid that match, in displayed order.
    pub result_matches: Vec<CellMatch>,
    pub current: Option<usize>,
    pub truncated: bool,
    pub error: Option<String>,
    /// The text `matches` belong to.
    text: Rope,
    highlights: Option<RangeDecorationCollection>,
    _watch: Option<Subscription>,
    _subs: Vec<Subscription>,
    /// Identifies the running result search; an older one stops.
    search_id: u64,
    /// The grid view version the result matches were found in.
    grid_version: u64,
}

impl FindBar {
    pub fn label(&self) -> String {
        match &self.error {
            Some(why) => why.clone(),
            None => engine::count_label(
                self.current,
                if self.target == FindTarget::Results {
                    self.result_matches.len()
                } else {
                    self.matches.len()
                },
                self.truncated,
            ),
        }
    }
}

impl NexqlDesktopApp {
    fn find_editor(&self, target: FindTarget) -> Entity<EditorState> {
        match target {
            FindTarget::Query => self.editor.clone(),
            FindTarget::NotebookSql => self.notebook_editor.clone(),
            FindTarget::NotebookNote => self.notebook_md_editor.clone(),
            FindTarget::NotebookText => self.notebook_text_editor.clone(),
            FindTarget::Results => self.editor.clone(),
        }
    }

    /// The grid is showing a result and the find bar is for it.
    fn results_find_available(&self, cx: &App) -> bool {
        self.active_result_tab == ResultTab::Results
            && self.ws.pane.table.read(cx).delegate().active().is_some()
    }

    /// The editor on screen that find would search, if any.
    fn editor_find_target(&self) -> Option<FindTarget> {
        match self.active_rail {
            RailSection::Sql if !self.tabs.is_empty() => Some(FindTarget::Query),
            RailSection::Notebooks if self.notebook_ui.text_view => Some(FindTarget::NotebookText),
            RailSection::Notebooks if self.notebook_ui.editing => {
                if self.notebook.active_cell().is_some_and(|c| c.is_markdown()) {
                    Some(FindTarget::NotebookNote)
                } else {
                    Some(FindTarget::NotebookSql)
                }
            }
            _ => None,
        }
    }

    /// The editor or grid on screen that find would search, if any.
    pub(super) fn find_target(&self, window: &Window, cx: &App) -> Option<FindTarget> {
        let grid_focused = self.ws.pane.table.focus_handle(cx).is_focused(window);
        let results_bar_focused = self.find.as_ref().is_some_and(|b| {
            b.open
                && b.target == FindTarget::Results
                && b.query.read(cx).focus_handle(cx).is_focused(window)
        });
        if self.results_find_available(cx) && (grid_focused || results_bar_focused) {
            return Some(FindTarget::Results);
        }
        self.editor_find_target()
    }

    /// `Ctrl+F` (`replace` false) and `Ctrl+H`: shows the bar over the editor,
    /// seeded with the selection, and puts the keys in it.
    pub(super) fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_rail == RailSection::Notebooks
            && !self.notebook_ui.text_view
            && !self.notebook_ui.editing
        {
            self.edit_notebook_cell(window, cx);
        }
        let Some(target) = self.find_target(window, cx) else {
            self.warn(
                "Find works in a SQL tab, a notebook or the results grid.",
                cx,
            );
            return;
        };
        if self.find.is_none() {
            self.find = Some(self.new_find_bar(target, window, cx));
        }
        if target == FindTarget::Results {
            self.retarget_find_results(cx);
            let field = self.find.as_ref().map(|b| b.query.clone());
            if let Some(bar) = self.find.as_mut() {
                bar.open = true;
                bar.replace_open = false;
            }
            if let Some(field) = field {
                field.update(cx, |input, cx| {
                    input.select_all(window, cx);
                    input.focus(window, cx);
                });
            }
            self.refresh_find_results(true, cx);
            return;
        }
        self.retarget_find(target, cx);
        let editor = self.find_editor(target);
        let (selected, anchor) = {
            let state = editor.read(cx);
            (
                state.selected_text().to_string(),
                state.selected_range().start,
            )
        };
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        bar.open = true;
        bar.replace_open = replace;
        if let Some(seed) = engine::seed_query(&selected, bar.options.regex) {
            bar.query
                .update(cx, |input, cx| input.set_value(seed, window, cx));
        }
        let seeded = !bar.query.read(cx).value().is_empty();
        let field = if replace && seeded {
            bar.replacement.clone()
        } else {
            bar.query.clone()
        };
        field.update(cx, |input, cx| {
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        self.refresh_find(Some(anchor), true, cx);
    }

    fn new_find_bar(
        &mut self,
        target: FindTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FindBar {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
        let replacement = cx.new(|cx| InputState::new(window, cx).placeholder("Replace"));
        let subs = vec![
            cx.subscribe_in(&query, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.refresh_find_from_query(cx),
                InputEvent::PressEnter { shift, .. } => this.find_step(!shift, window, cx),
                _ => {}
            }),
            cx.subscribe_in(&replacement, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.replace_one(window, cx);
                }
            }),
        ];
        FindBar {
            open: false,
            replace_open: false,
            target,
            query,
            replacement,
            options: FindOptions::default(),
            matches: Vec::new(),
            result_matches: Vec::new(),
            current: None,
            truncated: false,
            error: None,
            text: Rope::new(),
            highlights: None,
            _watch: None,
            _subs: subs,
            search_id: 0,
            grid_version: 0,
        }
    }

    /// Gives the bar's highlights and the result search back to the grid.
    fn retarget_find_results(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.find.as_mut().and_then(|b| b.highlights.take()) {
            old.dispose(cx);
        }
        if let Some(bar) = self.find.as_mut() {
            bar.target = FindTarget::Results;
            bar.text = Rope::new();
            bar.matches.clear();
            bar.result_matches.clear();
            bar.current = None;
            bar.replace_open = false;
            bar.error = None;
            bar.truncated = false;
            bar._watch = None;
            bar.search_id = bar.search_id.wrapping_add(1);
        }
        self.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().clear_find_highlights();
            cx.notify();
        });
        cx.notify();
    }

    /// Moves the highlights and the edit watch to `target`'s editor.
    fn retarget_find(&mut self, target: FindTarget, cx: &mut Context<Self>) {
        let editor = self.find_editor(target);
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        if bar.target == target && bar.highlights.is_some() {
            return;
        }
        if let Some(old) = bar.highlights.take() {
            old.dispose(cx);
        }
        bar.target = target;
        bar.text = Rope::new();
        bar.result_matches.clear();
        bar.highlights = Some(editor.update(cx, |e, cx| {
            e.create_range_decorations_collection(vec![], cx)
        }));
        // Typing in the editor, or a tab or cell swapping its text, moves the
        // matches.
        bar._watch = Some(cx.observe(&editor, move |this, editor, cx| {
            let stale = this.find.as_ref().is_some_and(|bar| {
                bar.open && bar.target == target && *editor.read(cx).text() != bar.text
            });
            if stale {
                this.refresh_find(None, false, cx);
            }
        }));
    }

    pub(super) fn refresh_find_from_query(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.find.as_ref().map(|b| b.target) else {
            return;
        };
        if target == FindTarget::Results {
            self.refresh_find_results(true, cx);
            return;
        }
        let anchor = self.find_editor(target).read(cx).selected_range().start;
        self.refresh_find(Some(anchor), true, cx);
    }

    /// Finds the matches again. `from` picks the current one (the first at
    /// or after it); without it the current one is the selected match.
    /// `reveal` selects and scrolls to it.
    fn refresh_find(&mut self, from: Option<usize>, reveal: bool, cx: &mut Context<Self>) {
        let Some(target) = self.find.as_ref().map(|b| b.target) else {
            return;
        };
        if target == FindTarget::Results {
            self.refresh_find_results(from.is_some(), cx);
            return;
        }
        let editor = self.find_editor(target);
        let (text, selection) = {
            let state = editor.read(cx);
            (state.text().clone(), state.selected_range())
        };
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        let source = text.to_string();
        let query = bar.query.read(cx).value();
        bar.error = None;
        bar.truncated = false;
        bar.matches.clear();
        match engine::compile(&query, bar.options) {
            Ok(Some(matcher)) => {
                (bar.matches, bar.truncated) = matcher.find(&source, MATCH_LIMIT);
            }
            Ok(None) => {}
            Err(why) => bar.error = Some(why),
        }
        bar.current = match from {
            Some(at) => engine::at_or_after(&bar.matches, at),
            None => bar.matches.iter().position(|m| *m == selection),
        };
        bar.text = text;
        let current = bar.current.and_then(|i| bar.matches.get(i).cloned());
        self.paint_find(cx);
        if reveal && let Some(range) = current {
            editor.update(cx, |e, cx| e.set_selected_range(range, cx));
        }
        cx.notify();
    }

    /// Drops the matches when displayed coordinates change meaning.
    pub(super) fn on_grid_view_changed(&mut self, cx: &mut Context<Self>) {
        let Some(bar) = self.find.as_ref() else {
            return;
        };
        // The bar belongs to the grid on screen, not to a connection whose run
        // ends in the background or a pane that is hidden.
        if self.background || self.pane_hidden || !bar.open || bar.target != FindTarget::Results {
            return;
        }
        self.refresh_find_results(false, cx);
    }

    fn clear_result_find_marks(&mut self, cx: &mut Context<Self>) {
        self.ws.pane.table.update(cx, |table, cx| {
            table.delegate_mut().clear_find_highlights();
            cx.notify();
        });
    }

    /// Searches the shown rows and columns again. The first slice runs now so
    /// small results answer at once; the rest yield between slices so a
    /// large, partly spilled result does not block the window.
    pub(super) fn refresh_find_results(&mut self, select_first: bool, cx: &mut Context<Self>) {
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        bar.error = None;
        bar.truncated = false;
        bar.result_matches.clear();
        bar.current = None;
        let query = bar.query.read(cx).value().to_string();
        let options = bar.options;
        bar.search_id = bar.search_id.wrapping_add(1);
        let search_id = bar.search_id;
        self.clear_result_find_marks(cx);
        let matcher = match engine::compile(&query, options) {
            Ok(Some(matcher)) => Rc::new(matcher),
            Ok(None) => {
                cx.notify();
                return;
            }
            Err(why) => {
                if let Some(bar) = self.find.as_mut() {
                    bar.error = Some(why);
                }
                cx.notify();
                return;
            }
        };
        let (version, total) = {
            let delegate = self.ws.pane.table.read(cx).delegate();
            (delegate.view_version(), delegate.visible_rows_count())
        };
        if let Some(bar) = self.find.as_mut() {
            bar.grid_version = version;
        }
        let end = total.min(RESULT_SLICE_ROWS);
        let mut matches = Vec::new();
        let mut truncated = false;
        {
            let delegate = self.ws.pane.table.read(cx).delegate();
            scan_result_rows(delegate, &matcher, 0, end, &mut matches, &mut truncated);
        }
        if truncated || end >= total {
            self.apply_result_find(matches, truncated, select_first, cx);
            return;
        }
        let mut row = end;
        cx.spawn(async move |this, cx| {
            loop {
                let matcher = matcher.clone();
                let status = this.update(cx, |app, cx| -> Option<bool> {
                    let bar = app.find.as_ref()?;
                    if !bar.open || bar.target != FindTarget::Results || bar.search_id != search_id
                    {
                        return None;
                    }
                    let delegate = app.ws.pane.table.read(cx).delegate();
                    if delegate.view_version() != version {
                        return None;
                    }
                    let total = delegate.visible_rows_count();
                    if row >= total {
                        return Some(true);
                    }
                    let end = (row + RESULT_SLICE_ROWS).min(total);
                    scan_result_rows(delegate, &matcher, row, end, &mut matches, &mut truncated);
                    row = end;
                    Some(truncated || row >= total)
                });
                match status {
                    Ok(Some(true)) => {
                        let result = matches.clone();
                        let _ = this.update(cx, |app, cx| {
                            app.apply_result_find(result, truncated, select_first, cx);
                        });
                        break;
                    }
                    Ok(Some(false)) => {}
                    _ => break,
                }
                cx.background_executor()
                    .timer(std::time::Duration::ZERO)
                    .await;
            }
        })
        .detach();
        cx.notify();
    }

    fn apply_result_find(
        &mut self,
        matches: Vec<CellMatch>,
        truncated: bool,
        select_first: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        if !bar.open || bar.target != FindTarget::Results {
            return;
        }
        bar.result_matches = matches;
        bar.truncated = truncated;
        bar.current = (select_first && !bar.result_matches.is_empty()).then_some(0);
        let marks: Vec<(usize, usize)> =
            bar.result_matches.iter().map(|m| (m.row, m.col)).collect();
        let target = bar.current.and_then(|i| bar.result_matches.get(i)).copied();
        let current = target.map(|m| (m.row, m.col));
        let table = self.ws.pane.table.clone();
        table.update(cx, |table, cx| {
            table.delegate_mut().set_find_highlights(marks, current);
            if select_first && let Some(m) = target {
                table.delegate_mut().clear_block();
                table.set_selected_cell(m.row, m.col, cx);
                table.scroll_to_row(m.row, cx);
                table.scroll_to_col(m.col, cx);
            }
            cx.notify();
        });
        if select_first && let Some(m) = target {
            let source = self
                .ws
                .pane
                .table
                .read(cx)
                .delegate()
                .layout()
                .source(m.col);
            if let Some(source) = source {
                self.ws.pane.selected_cell = Some((m.row, source));
            }
        }
        self.refresh_grid_stats(cx);
        cx.notify();
    }

    fn find_step_results(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        let len = bar.result_matches.len();
        let Some(next) = next_result_match(bar.current, len, forward) else {
            return;
        };
        bar.current = Some(next);
        let m = bar.result_matches[next];
        let table = self.ws.pane.table.clone();
        table.update(cx, |table, cx| {
            table.delegate_mut().set_find_current(Some((m.row, m.col)));
            table.delegate_mut().clear_block();
            table.set_selected_cell(m.row, m.col, cx);
            table.scroll_to_row(m.row, cx);
            table.scroll_to_col(m.col, cx);
            cx.notify();
        });
        let source = self
            .ws
            .pane
            .table
            .read(cx)
            .delegate()
            .layout()
            .source(m.col);
        if let Some(source) = source {
            self.ws.pane.selected_cell = Some((m.row, source));
        }
        self.refresh_grid_stats(cx);
        cx.notify();
    }

    fn paint_find(&self, cx: &mut Context<Self>) {
        let Some(bar) = self.find.as_ref() else {
            return;
        };
        let Some(highlights) = bar.highlights.clone() else {
            return;
        };
        if !bar.open {
            highlights.clear(cx);
            return;
        }
        let fill = self.ca(self.palette.warn, 0.28);
        let frame = self.c(self.palette.accent);
        let mut marks: Vec<RangeDecoration> = bar
            .matches
            .iter()
            .map(|m| {
                RangeDecoration::new(m.clone())
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(fill)
            })
            .collect();
        if let Some(m) = bar.current.and_then(|i| bar.matches.get(i)) {
            marks.push(
                RangeDecoration::new(m.clone())
                    .with_style(RangeDecorationStyle::Frame)
                    .with_color(frame),
            );
        }
        highlights.set(marks, cx);
    }

    /// Enter / F3 (`forward`) and Shift+Enter / Shift+F3. Opens the bar when
    /// it is closed.
    pub(super) fn find_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.find.as_ref().map(|b| b.target);
        let open = self.find.as_ref().is_some_and(|b| b.open)
            && match target {
                Some(FindTarget::Results) => self.results_find_available(cx),
                Some(t) => self.find_target(window, cx) == Some(t),
                None => false,
            };
        if !open {
            self.open_find(false, window, cx);
            return;
        }
        if target == Some(FindTarget::Results) {
            self.find_step_results(forward, cx);
            return;
        }
        let Some(target) = target else {
            return;
        };
        let editor = self.find_editor(target);
        if self
            .find
            .as_ref()
            .is_some_and(|b| *editor.read(cx).text() != b.text)
        {
            self.refresh_find(None, false, cx);
        }
        let selection = editor.read(cx).selected_range();
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        let Some(next) = engine::step(&bar.matches, &selection, forward) else {
            return;
        };
        bar.current = Some(next);
        let range = bar.matches[next].clone();
        self.paint_find(cx);
        editor.update(cx, |e, cx| e.set_selected_range(range, cx));
        cx.notify();
    }

    /// Replaces the current match and goes to the next one. When no match is
    /// selected it only goes to the next one, so the first press shows what
    /// the second replaces.
    pub(super) fn replace_one(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = self.find.as_ref() else {
            return;
        };
        let editor = self.find_editor(bar.target);
        let (source, selection) = {
            let state = editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let Ok(Some(matcher)) = engine::compile(&bar.query.read(cx).value(), bar.options) else {
            return;
        };
        let (matches, _) = matcher.find(&source, MATCH_LIMIT);
        if !matches.contains(&selection) {
            self.find_step(true, window, cx);
            return;
        }
        let replacement = bar.replacement.read(cx).value();
        let new = matcher.replacement_for(&source, &selection, &replacement);
        let resume = selection.start + new.len();
        editor.update(cx, |e, cx| {
            e.set_selected_range(selection, cx);
            e.replace(new, window, cx);
        });
        self.refresh_find(Some(resume), true, cx);
    }

    /// Replaces every match as one edit, so one undo brings them all back.
    pub(super) fn replace_all_matches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = self.find.as_ref() else {
            return;
        };
        let editor = self.find_editor(bar.target);
        let (source, cursor) = {
            let state = editor.read(cx);
            (state.value().to_string(), state.cursor())
        };
        let Ok(Some(matcher)) = engine::compile(&bar.query.read(cx).value(), bar.options) else {
            return;
        };
        let replacement = bar.replacement.read(cx).value();
        let (new, count) = matcher.replace_all(&source, &replacement);
        if count == 0 {
            return;
        }
        editor.update(cx, |e, cx| {
            e.replace_all(new.clone(), window, cx);
            let at = cursor.min(new.len());
            e.set_selected_range(at..at, cx);
        });
        self.log(format!(
            "Replaced {count} match{}.",
            if count == 1 { "" } else { "es" }
        ));
        self.refresh_find(None, false, cx);
    }

    /// Escape: hides the bar and its highlights and gives the keys back to
    /// the editor, with the current match selected.
    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = self.find.as_mut() else {
            return;
        };
        bar.open = false;
        bar.search_id = bar.search_id.wrapping_add(1);
        let target = bar.target;
        self.paint_find(cx);
        if target == FindTarget::Results {
            let table = self.ws.pane.table.clone();
            table.update(cx, |table, cx| {
                table.delegate_mut().clear_find_highlights();
                cx.notify();
            });
            table.focus_handle(cx).focus(window, cx);
        } else {
            self.find_editor(target)
                .update(cx, |e, cx| e.focus(window, cx));
        }
        cx.notify();
    }

    fn toggle_find_option(
        &mut self,
        change: impl FnOnce(&mut FindOptions),
        cx: &mut Context<Self>,
    ) {
        if let Some(bar) = self.find.as_mut() {
            change(&mut bar.options);
            self.refresh_find_from_query(cx);
        }
    }

    /// The bar over the SQL editor (`sql` true) or the notebook, when it is
    /// open for the editor on screen there.
    pub(super) fn render_find_bar(&self, sql: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let surface = if sql {
            FindSurface::Sql
        } else {
            FindSurface::Notebook
        };
        self.render_find_bar_on(surface, cx)
    }

    /// The bar over the results grid, while it is open for it.
    pub(super) fn render_result_find_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.render_find_bar_on(FindSurface::Results, cx)
    }

    fn render_find_bar_on(
        &self,
        surface: FindSurface,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bar = self.find.as_ref()?;
        let on_screen = bar.open
            && match surface {
                FindSurface::Sql => {
                    bar.target == FindTarget::Query && self.editor_find_target() == Some(bar.target)
                }
                FindSurface::Notebook => {
                    matches!(
                        bar.target,
                        FindTarget::NotebookSql
                            | FindTarget::NotebookNote
                            | FindTarget::NotebookText
                    ) && self.editor_find_target() == Some(bar.target)
                }
                FindSurface::Results => {
                    bar.target == FindTarget::Results && self.results_find_available(cx)
                }
            };
        if !on_screen {
            return None;
        }
        let show_replace = surface != FindSurface::Results;
        let p = &self.palette;
        let options = bar.options;
        let toggle = |id: &'static str,
                      icon: LucideIcon,
                      tip: &'static str,
                      on: bool,
                      change: fn(&mut FindOptions)| {
            self.icon_button_sized(id, icon, tip, on, 24., 14.)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_find_option(change, cx)))
        };
        let field = |input: &Entity<InputState>, name: &'static str| {
            div()
                .w(zpx(260.))
                .child(Input::new(input).small().aria_label(name))
        };
        let gutter = || div().w(zpx(24.)).flex_shrink_0();
        let match_count = if bar.target == FindTarget::Results {
            bar.result_matches.len()
        } else {
            bar.matches.len()
        };
        let label_color = if bar.error.is_some() {
            self.c(p.err)
        } else if match_count == 0 && !bar.query.read(cx).value().is_empty() {
            self.c(p.warn)
        } else {
            self.c(p.fg_muted)
        };
        let mut find_row = h_flex().gap_1().items_center();
        if show_replace {
            find_row = find_row.child(
                self.icon_button_sized(
                    "find-toggle-replace",
                    if bar.replace_open {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    },
                    self.tip("Toggle replace", "replace"),
                    bar.replace_open,
                    24.,
                    14.,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let replace = !this.find.as_ref().is_some_and(|b| b.replace_open);
                    this.open_find(replace, window, cx);
                })),
            );
        }
        let find_row = find_row
            .child(field(&bar.query, "Find"))
            .child(toggle(
                "find-case",
                LucideIcon::CaseSensitive,
                "Match case",
                options.match_case,
                |o| o.match_case = !o.match_case,
            ))
            .child(toggle(
                "find-word",
                LucideIcon::WholeWord,
                "Whole word",
                options.whole_word,
                |o| o.whole_word = !o.whole_word,
            ))
            .child(toggle(
                "find-regex",
                LucideIcon::Regex,
                "Regular expression",
                options.regex,
                |o| o.regex = !o.regex,
            ))
            .child(
                div()
                    .id("find-count")
                    .min_w(zpx(80.))
                    .max_w(zpx(320.))
                    .px_1()
                    .truncate()
                    .text_small()
                    .text_color(label_color)
                    .child(bar.label()),
            )
            .child(
                self.icon_button_sized(
                    "find-prev",
                    LucideIcon::ChevronUp,
                    "Previous match (Shift Enter, Shift F3)",
                    false,
                    24.,
                    14.,
                )
                .on_click(cx.listener(|this, _, window, cx| this.find_step(false, window, cx))),
            )
            .child(
                self.icon_button_sized(
                    "find-next",
                    LucideIcon::ChevronDown,
                    "Next match (Enter, F3)",
                    false,
                    24.,
                    14.,
                )
                .on_click(cx.listener(|this, _, window, cx| this.find_step(true, window, cx))),
            )
            .child(
                self.icon_button_sized(
                    "find-close",
                    LucideIcon::X,
                    "Close (Escape)",
                    false,
                    24.,
                    14.,
                )
                .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            );
        let replace_row = (show_replace && bar.replace_open).then(|| {
            h_flex()
                .gap_1()
                .items_center()
                .child(gutter())
                .child(field(&bar.replacement, "Replace with"))
                .child(
                    self.icon_button_sized(
                        "find-replace-one",
                        LucideIcon::Replace,
                        "Replace (Enter)",
                        false,
                        24.,
                        14.,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.replace_one(window, cx))),
                )
                .child(
                    self.icon_button_sized(
                        "find-replace-all",
                        LucideIcon::ReplaceAll,
                        "Replace all",
                        false,
                        24.,
                        14.,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.replace_all_matches(window, cx)),
                    ),
                )
        });
        Some(
            v_flex()
                .id("find-bar")
                .key_context("NexqlFindBar")
                .on_action(cx.listener(|this, _: &Escape, window, cx| this.close_find(window, cx)))
                .flex_shrink_0()
                .gap_1()
                .px_2()
                .py_1()
                .bg(self.c(p.bg1))
                .border_b_1()
                .border_color(self.c(p.border))
                .child(find_row)
                .children(replace_row)
                .into_any_element(),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FindSurface {
    Sql,
    Notebook,
    Results,
}

/// The next match index, wrapping round; `None` when there are no matches.
fn next_result_match(current: Option<usize>, len: usize, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(if forward {
        current.map_or(0, |i| (i + 1) % len)
    } else {
        current.map_or(len - 1, |i| (i + len - 1) % len)
    })
}

/// Tests `matcher` against rows `from..to` of the shown grid in display
/// order, appending matching cells and stopping at the match limit.
fn scan_result_rows(
    delegate: &crate::grid::ResultGridDelegate,
    matcher: &engine::Matcher,
    from: usize,
    to: usize,
    matches: &mut Vec<CellMatch>,
    truncated: &mut bool,
) {
    let cols = delegate.layout().shown().len();
    for row in from..to {
        for col in 0..cols {
            let Some(text) = delegate.cell_search_text(row, col) else {
                continue;
            };
            if !matcher.is_match(&text) {
                continue;
            }
            if matches.len() >= MATCH_LIMIT {
                *truncated = true;
                return;
            }
            matches.push(CellMatch { row, col });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{ResultGridDelegate, SpillConfig};
    use nexql_desktop_engine::{ColumnSchema, ResultPage};
    use std::path::Path;

    fn grid(dir: &Path) -> ResultGridDelegate {
        let palette = nexql_theme::ThemePalette::from(
            nexql_theme::find_theme("nexql-sentinel-prod").unwrap(),
        );
        let mut grid = ResultGridDelegate::empty(
            &palette,
            SpillConfig {
                dir: dir.to_path_buf(),
                budget_bytes: 0,
            },
        );
        let schema = vec![
            ColumnSchema::new("a", "text"),
            ColumnSchema::new("b", "text"),
        ];
        grid.begin_result(0, "SELECT ...".into(), schema.clone())
            .unwrap();
        grid.push_page(
            0,
            ResultPage::from_text_rows(
                0,
                &schema,
                vec![
                    vec![Some("a".into()), Some("x".into())],
                    vec![Some("y".into()), Some("a".into())],
                ],
            ),
        )
        .unwrap();
        grid
    }

    #[test]
    fn result_matches_follow_display_order_and_wrap() {
        let dir = tempfile::tempdir().unwrap();
        let grid = grid(dir.path());
        let matcher = engine::compile("a", FindOptions::default())
            .unwrap()
            .unwrap();
        let mut matches = Vec::new();
        let mut truncated = false;
        scan_result_rows(&grid, &matcher, 0, 2, &mut matches, &mut truncated);
        assert_eq!(
            matches,
            vec![CellMatch { row: 0, col: 0 }, CellMatch { row: 1, col: 1 }]
        );
        assert!(!truncated);

        assert_eq!(next_result_match(None, 2, true), Some(0));
        assert_eq!(next_result_match(Some(0), 2, true), Some(1));
        assert_eq!(next_result_match(Some(1), 2, true), Some(0));
        assert_eq!(next_result_match(Some(0), 2, false), Some(1));
        assert_eq!(next_result_match(Some(1), 2, false), Some(0));
        assert_eq!(next_result_match(None, 2, false), Some(1));
        assert_eq!(next_result_match(Some(0), 0, true), None);
    }
}
