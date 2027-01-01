//! Parameter prompt for SQL tabs (`:name` / `$1`) and jump-to-error state.
//!
//! Parameter values are kept in memory per tab only; they are never written to
//! disk, query history, or the audit log.

use std::ops::Range;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, hsla, prelude::FluentBuilder as _,
};
use uuid::Uuid;

use super::ui::{Btn, CARD_RADIUS, TextScale as _};
use super::{NexqlDesktopApp, RailSection, workspace_view};
use crate::access::FollowsFocus as _;
use crate::completion::SyntaxProblem;
use crate::kit::zpx;
use crate::sent_sql::{self, SentSql};
use crate::sql_params::{self, Placeholder, Values};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParamRunKind {
    Run,
    Explain {
        analyze: bool,
    },
    DryRun,
    /// The first run of a watched query.
    Watch,
}

struct ParamField {
    name: String,
    input: Entity<InputState>,
    is_null: bool,
    _sub: Subscription,
}

/// Modal state while asking the user for parameter values before running SQL.
pub(super) struct ParamsPrompt {
    kind: ParamRunKind,
    tab: Uuid,
    text: String,
    range: Range<usize>,
    found: Vec<Placeholder>,
    names: Vec<String>,
    fields: Vec<ParamField>,
    error: Option<String>,
}

impl ParamsPrompt {
    pub(super) fn new(
        kind: ParamRunKind,
        tab: Uuid,
        text: String,
        range: Range<usize>,
        found: Vec<Placeholder>,
    ) -> Self {
        let names = sql_params::names(&found);
        Self {
            kind,
            tab,
            text,
            range,
            found,
            names,
            fields: Vec::new(),
            error: None,
        }
    }
}

/// A server-reported error mapped back to the SQL tab that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ErrorMark {
    pub tab: Uuid,
    /// Full tab text when it ran; prevents jumping after edits.
    pub text: String,
    /// Byte range in `text` to underline and jump to.
    pub range: Range<usize>,
    /// 1-based line in `text`.
    pub line: usize,
    /// 1-based column (in characters) in `text`.
    pub column: usize,
    /// Short diagnostic message for the editor underline.
    pub message: String,
}

/// Splits a PostgreSQL error message before its trailing `\nAt character N`
/// line, when present, so the UI can render that line as a clickable link.
pub(super) fn split_position_line(message: &str) -> (&str, Option<&str>) {
    if let Some((head, tail)) = message.rsplit_once('\n')
        && tail.starts_with("At character ")
    {
        return (head, Some(tail));
    }
    (message, None)
}

impl NexqlDesktopApp {
    /// Opens the parameter prompt for a SQL tab run or explain.
    pub(super) fn open_params_prompt(
        &mut self,
        kind: ParamRunKind,
        tab: Uuid,
        text: String,
        range: Range<usize>,
        found: Vec<Placeholder>,
        cx: &mut Context<Self>,
    ) {
        self.params_prompt = Some(ParamsPrompt::new(kind, tab, text, range, found));
        cx.notify();
    }

    /// Lazily builds the prompt's text inputs once a `Window` is available in
    /// `render`, pre-filling the last values used in that tab.
    pub(super) fn prepare_params_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tab, names)) = self
            .params_prompt
            .as_ref()
            .filter(|p| p.fields.is_empty() && !p.names.is_empty())
            .map(|p| (p.tab, p.names.clone()))
        else {
            return;
        };
        let saved = self.tab_params.get(&tab).cloned().unwrap_or_default();
        let mut fields = Vec::with_capacity(names.len());
        let mut focus_target: Option<Entity<InputState>> = None;
        for (idx, name) in names.into_iter().enumerate() {
            let (is_null, initial) = match saved.get(&name) {
                Some(None) => (true, String::new()),
                Some(Some(val)) => (false, val.clone()),
                None => (false, String::new()),
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("value")
                    .default_value(initial)
            });
            let sub = cx.subscribe_in(
                &input,
                window,
                move |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit_params_prompt(window, cx),
                    InputEvent::Change => {
                        if let Some(prompt) = this.params_prompt.as_mut() {
                            if let Some(field) = prompt.fields.get_mut(idx) {
                                field.is_null = false;
                            }
                            prompt.error = None;
                            cx.notify();
                        }
                    }
                    _ => {}
                },
            );
            if focus_target.is_none() && !is_null {
                focus_target = Some(input.clone());
            }
            fields.push(ParamField {
                name,
                input,
                is_null,
                _sub: sub,
            });
        }
        let first_focus = focus_target.or_else(|| fields.first().map(|f| f.input.clone()));
        if let Some(prompt) = self.params_prompt.as_mut() {
            prompt.fields = fields;
        }
        if let Some(input) = first_focus {
            input.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    pub(super) fn cancel_params_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prompt) = self.params_prompt.take() {
            if prompt.kind == ParamRunKind::Watch {
                self.stop_watch("the parameters were cancelled", cx);
            }
            self.editor.update(cx, |editor, cx| {
                editor.focus_handle(cx).focus(window, cx);
            });
            cx.notify();
        }
    }

    pub(super) fn toggle_param_null(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(prompt) = self.params_prompt.as_mut()
            && let Some(field) = prompt.fields.get_mut(idx)
        {
            field.is_null = !field.is_null;
            prompt.error = None;
            cx.notify();
        }
    }

    pub(super) fn submit_params_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.params_prompt.as_ref() else {
            return;
        };
        let mut values = Values::with_capacity(prompt.fields.len());
        for field in &prompt.fields {
            let value = if field.is_null {
                None
            } else {
                Some(field.input.read(cx).value().to_string())
            };
            values.insert(field.name.clone(), value);
        }
        let substituted = SentSql::with_values(
            prompt.tab,
            prompt.text.clone(),
            prompt.range.clone(),
            &prompt.found,
            &values,
        );
        let (filled, sent) = match substituted {
            Ok(pair) => pair,
            Err(why) => {
                if let Some(prompt) = self.params_prompt.as_mut() {
                    prompt.error = Some(why);
                }
                cx.notify();
                return;
            }
        };
        let Some(prompt) = self.params_prompt.take() else {
            return;
        };
        // Keep values in memory only, per tab.
        self.tab_params
            .entry(prompt.tab)
            .or_default()
            .extend(values);
        self.editor.update(cx, |editor, cx| {
            editor.focus_handle(cx).focus(window, cx);
        });
        match prompt.kind {
            ParamRunKind::Run => self.execute_tab_sql(filled, Some(sent), cx),
            ParamRunKind::DryRun => self.open_dry_run(filled, Some(sent), cx),
            ParamRunKind::Watch => self.execute_watch_sql(filled, Some(sent), cx),
            ParamRunKind::Explain { analyze } => {
                self.execute_explain_sql(filled, Some(sent), analyze, cx)
            }
        }
        cx.notify();
    }

    pub(super) fn params_prompt_title(&self) -> &'static str {
        match self.params_prompt.as_ref().map(|p| &p.kind) {
            None | Some(ParamRunKind::Run) | Some(ParamRunKind::Watch) => "Query parameters",
            Some(ParamRunKind::DryRun) => "Dry run parameters",
            Some(ParamRunKind::Explain { analyze: false }) => "Explain parameters",
            Some(ParamRunKind::Explain { analyze: true }) => "Explain Analyze parameters",
        }
    }

    pub(super) fn render_params_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(prompt) = self.params_prompt.as_ref() else {
            return div().into_any_element();
        };
        let title = self.params_prompt_title();
        let action_label = match prompt.kind {
            ParamRunKind::Run | ParamRunKind::Watch => "Run",
            ParamRunKind::DryRun => "Continue",
            ParamRunKind::Explain { analyze: false } => "Explain",
            ParamRunKind::Explain { analyze: true } => "Explain Analyze",
        };
        let mono = cx.theme().mono_font_family.clone();
        let mut rows = v_flex().gap_2();
        for (idx, field) in prompt.fields.iter().enumerate() {
            let is_null = field.is_null;
            rows = rows.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(zpx(120.))
                            .truncate()
                            .font_family(mono.clone())
                            .font_weight(FontWeight::MEDIUM)
                            .text_small()
                            .text_color(self.c(self.palette.fg0))
                            .child(field.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(is_null, |el| el.opacity(0.45))
                            .child(
                                Input::new(&field.input)
                                    .aria_label(field.name.clone())
                                    .small(),
                            ),
                    )
                    .child(
                        self.button(
                            ("param-null", idx),
                            "NULL",
                            if is_null { Btn::Primary } else { Btn::Normal },
                        )
                        // Tab goes from value to value first.
                        .tab_index(1)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_param_null(idx, cx);
                        })),
                    ),
            );
        }
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.5))
            .child(
                v_flex()
                    .w(zpx(480.))
                    .gap_2()
                    .p_4()
                    .rounded(zpx(CARD_RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .shadow_lg()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(self.muted(
                        "Values are quoted as SQL literals and kept in memory for this tab only.",
                    ))
                    .child(
                        div()
                            .id("params-prompt-fields")
                            .max_h(zpx(320.))
                            .scrolls("params-prompt-fields")
                            .py_1()
                            .child(rows),
                    )
                    .when_some(prompt.error.clone(), |el, err| {
                        el.child(
                            div()
                                .text_small()
                                .text_color(self.c(self.palette.err))
                                .child(err),
                        )
                    })
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .pt_2()
                            .child(
                                self.button("params-cancel", "Cancel", Btn::Normal)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel_params_prompt(window, cx);
                                    })),
                            )
                            .child(
                                self.button("params-submit", action_label, Btn::Primary)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_params_prompt(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    // ----- Error jump ---------------------------------------------------------

    /// True while `mark`'s tab still exists and has the exact same text as when
    /// the query ran.
    pub(super) fn error_mark_valid(&self, mark: &ErrorMark) -> bool {
        self.tabs
            .iter()
            .any(|t| t.id == mark.tab && t.sql == mark.text)
    }

    /// Shows the server error diagnostic on the active tab when still valid,
    /// otherwise falls back to the live syntax diagnostic.
    pub(super) fn apply_editor_diagnostics(&mut self, cx: &mut Context<Self>) {
        let active_tab = self.tabs.get(self.active_tab);
        let problem = self
            .query_error
            .as_ref()
            .filter(|mark| active_tab.is_some_and(|t| t.id == mark.tab && t.sql == mark.text))
            .map(|mark| SyntaxProblem {
                range: mark.range.clone(),
                message: mark.message.clone(),
                uncertain: false,
            })
            .or_else(|| self.syntax.clone());
        self.editor.update(cx, |editor, cx| {
            workspace_view::show_problem(editor, problem, cx);
        });
    }

    /// Clears any server-error underline in the editor.
    pub(super) fn clear_query_error(&mut self, cx: &mut Context<Self>) {
        if self.query_error.take().is_some() {
            self.apply_editor_diagnostics(cx);
        }
    }

    /// Maps a failed run's `DbErrorInfo.position` back into the editor, marks
    /// it, and moves the cursor there when the tab has not changed since the
    /// run. Returns the mark so Messages can link to it.
    pub(super) fn record_query_error(
        &mut self,
        sent: &SentSql,
        sql: &str,
        statement: usize,
        position: u32,
        summary: String,
        cx: &mut Context<Self>,
    ) -> Option<ErrorMark> {
        let range = sent.locate(sql, statement, position)?;
        let (line, column) = sent_sql::line_and_column(&sent.text, range.start);
        let mark = ErrorMark {
            tab: sent.tab,
            text: sent.text.clone(),
            range: range.clone(),
            line,
            column,
            message: summary,
        };
        let same_active_tab = !self.background
            && !self.pane_hidden
            && self
                .tabs
                .get(self.active_tab)
                .is_some_and(|t| t.id == mark.tab && t.sql == mark.text)
            && self.editor.read(cx).value().as_ref() == mark.text.as_str();
        if same_active_tab {
            self.query_error = Some(mark.clone());
            self.apply_editor_diagnostics(cx);
            let at = range.start.min(mark.text.len());
            self.editor.update(cx, |editor, cx| {
                editor.set_selected_range(at..at, cx);
            });
        }
        Some(mark)
    }

    /// Jumps to `mark` in its SQL tab if the text has not changed since the
    /// failed run.
    pub(super) fn jump_to_error(
        &mut self,
        mark: &ErrorMark,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_idx) = self
            .tabs
            .iter()
            .position(|t| t.id == mark.tab && t.sql == mark.text)
        else {
            return;
        };
        self.active_rail = RailSection::Sql;
        if self.active_tab != tab_idx {
            self.select_tab(tab_idx, window, cx);
        }
        if self.editor.read(cx).value().as_ref() != mark.text.as_str() {
            return;
        }
        self.query_error = Some(mark.clone());
        self.apply_editor_diagnostics(cx);
        let at = mark.range.start.min(mark.text.len());
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(at..at, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::split_position_line;

    #[test]
    fn splits_at_character_line() {
        let msg = "Query error: ERROR 42601: syntax error\nAt character 12";
        assert_eq!(
            split_position_line(msg),
            (
                "Query error: ERROR 42601: syntax error",
                Some("At character 12")
            )
        );
        let plain = "Query error: ERROR 42601: syntax error";
        assert_eq!(split_position_line(plain), (plain, None));
    }
}
