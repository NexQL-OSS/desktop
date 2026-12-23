//! Snippets in the editors: giving a saved query its word, and moving through
//! the places a snippet leaves open with Tab.

use gpui_kit::component::input::{EditorState, IndentInline, Input, InputEvent, InputState};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, hsla, prelude::FluentBuilder as _,
};
use std::ops::Range;

use super::ui::{Btn, CARD_RADIUS, TextScale as _};
use super::{NexqlDesktopApp, windows::Change};
use crate::kit::zpx;
use crate::snippets;

/// The question for a saved query's word.
pub(super) struct WordPrompt {
    query: String,
    title: String,
    pub input: Entity<InputState>,
    pub error: Option<String>,
    _sub: Subscription,
}

/// A snippet that was just inserted, while Tab still goes to its next place.
pub(super) struct SnippetSession {
    editor: Entity<EditorState>,
    /// The places not visited yet, in order.
    left: Vec<Range<usize>>,
    /// Length of the text they were counted in.
    length: usize,
}

/// `stops` after an edit that ended at `caret` and made the text `grown`
/// bytes longer. Places the edit ran over are gone.
fn shifted(stops: &[Range<usize>], caret: usize, grown: isize) -> Vec<Range<usize>> {
    // Where the replaced text ended, before the edit.
    let old_end = caret.saturating_add_signed(-grown);
    stops
        .iter()
        .filter_map(|stop| {
            if stop.start >= old_end {
                Some(stop.start.checked_add_signed(grown)?..stop.end.checked_add_signed(grown)?)
            } else if stop.end <= caret.min(old_end) {
                Some(stop.clone())
            } else {
                None
            }
        })
        .collect()
}

impl NexqlDesktopApp {
    /// Reads the snippets again: the files and the saved queries with a word.
    pub(super) fn reload_snippets(&mut self) {
        let (mut all, problems) = snippets::load(&self.env.config_dir.join("snippets"));
        for problem in problems {
            self.log(problem);
        }
        // A saved query wins over a file that uses the same word.
        let mut own = snippets::from_saved(&self.saved_queries);
        all.retain(|s| own.iter().all(|o| o.word != s.word));
        own.append(&mut all);
        *self.snippets.borrow_mut() = own;
    }

    /// After a change in `editor`: starts on the places of a snippet that was
    /// just completed, or keeps the ones that are left in the right spot.
    pub(super) fn follow_snippet(&mut self, editor: &Entity<EditorState>, cx: &mut Context<Self>) {
        let (text, caret) = {
            let state = editor.read(cx);
            (state.value().to_string(), state.cursor())
        };
        // The list for this very change may be there already, so it is only
        // emptied once a snippet from it was chosen.
        let inserted = self
            .snippets_offered
            .borrow()
            .iter()
            .find(|(start, snippet)| {
                caret == start + snippet.text.len()
                    && text.get(*start..caret) == Some(snippet.text.as_str())
            })
            .cloned();
        if let Some((start, snippet)) = inserted {
            self.snippets_offered.borrow_mut().clear();
            self.snippet_session = Some(SnippetSession {
                editor: editor.clone(),
                left: snippet
                    .stops
                    .iter()
                    .map(|stop| stop.start + start..stop.end + start)
                    .collect(),
                length: text.len(),
            });
            self.next_snippet_stop(cx);
            return;
        }
        let Some(session) = self.snippet_session.as_mut() else {
            return;
        };
        if session.editor != *editor {
            self.snippet_session = None;
            return;
        }
        let grown = text.len() as isize - session.length as isize;
        session.left = shifted(&session.left, caret, grown);
        session.length = text.len();
        if session.left.is_empty() {
            self.snippet_session = None;
        }
    }

    /// Selects the next open place. False when there is none.
    fn next_snippet_stop(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.snippet_session.as_mut() else {
            return false;
        };
        if session.left.is_empty() {
            self.snippet_session = None;
            return false;
        }
        let stop = session.left.remove(0);
        let editor = session.editor.clone();
        if session.left.is_empty() {
            self.snippet_session = None;
        }
        editor.update(cx, |editor, cx| editor.set_selected_range(stop, cx));
        cx.notify();
        true
    }

    /// Tab, before the editor indents with it.
    pub(super) fn on_tab_in_snippet(
        &mut self,
        _: &IndentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let here = self.snippet_session.as_ref().is_some_and(|s| {
            let editor = s.editor.read(cx);
            // An open list of suggestions takes Tab first.
            editor.focus_handle(cx).is_focused(window) && !editor.completion_menu_state().open
        });
        if here && self.next_snippet_stop(cx) {
            cx.stop_propagation();
        }
    }

    pub(super) fn end_snippet(&mut self) {
        self.snippet_session = None;
    }

    pub(super) fn ask_snippet_word(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(query) = self.saved_queries.iter().find(|q| q.id == id) else {
            return;
        };
        let word = snippets::word_of(query).unwrap_or_default();
        let (query, title) = (query.id.clone(), query.title.clone());
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. top")
                .default_value(word)
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_snippet_word(window, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.word_prompt = Some(WordPrompt {
            query,
            title,
            input,
            error: None,
            _sub: sub,
        });
        cx.notify();
    }

    pub(super) fn close_word_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.word_prompt = None;
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    pub(super) fn save_snippet_word(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.word_prompt.as_mut() else {
            return;
        };
        let word = prompt.input.read(cx).value().trim().to_string();
        let taken = self
            .saved_queries
            .iter()
            .find(|q| q.id != prompt.query && snippets::word_of(q).as_deref() == Some(&word));
        let problem = match (snippets::check_word(&word), taken) {
            (Err(why), _) => Some(why),
            (_, Some(other)) => Some(format!("\"{}\" uses that word.", other.title)),
            _ => None,
        };
        if problem.is_some() {
            prompt.error = problem;
            cx.notify();
            return;
        }
        let saved = self
            .saved_queries
            .iter()
            .find(|q| q.id == prompt.query)
            .cloned()
            .map(|mut query| {
                query.tags_json = snippets::with_word(&query.tags_json, &word);
                self.env.state_store.upsert_saved_query(&query)
            });
        if let Some(Err(why)) = saved {
            prompt.error = Some(format!("Could not save it: {why}"));
            cx.notify();
            return;
        }
        self.reload_saved_queries();
        self.publish(Change::SavedQueries);
        self.close_word_prompt(window, cx);
    }

    pub(super) fn render_word_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(prompt) = self.word_prompt.as_ref() else {
            return div().into_any_element();
        };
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
                    .w(zpx(420.))
                    .gap_2()
                    .p_4()
                    .rounded(zpx(CARD_RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .shadow_lg()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Snippet word for \"{}\"", prompt.title)),
                    )
                    .child(self.muted(
                        "Type this word in an editor to complete the whole query. $1, $2 and ${1:text} in the query are places Tab stops at. Leave it empty for none.",
                    ))
                    .child(Input::new(&prompt.input).aria_label("Snippet word").small())
                    .when_some(prompt.error.clone(), |el, why| {
                        el.child(
                            div()
                                .text_small()
                                .text_color(self.c(self.palette.err))
                                .child(why),
                        )
                    })
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .pt_2()
                            .child(
                                self.button("snippet-word-cancel", "Cancel", Btn::Normal)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_word_prompt(window, cx);
                                    })),
                            )
                            .child(
                                self.button("snippet-word-save", "Save", Btn::Primary)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_snippet_word(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::slice::from_ref;

    use super::*;

    #[test]
    fn places_move_with_what_is_typed_before_them() {
        // "a|b|c": places at 2..3 and 6..6, typing in front of both.
        let stops = [2..3, 6..6];
        assert_eq!(shifted(&stops, 1, 1), [3..4, 7..7]);
        // Three characters typed at 4 only move the second.
        assert_eq!(shifted(&stops, 7, 3), [2..3, 9..9]);
        // Two deleted at 4 (the text from 4 to 6).
        assert_eq!(shifted(&stops, 4, -2), [2..3, 4..4]);
        // Deleting 1..5 takes the first place with it.
        assert_eq!(shifted(&stops, 1, -4), from_ref(&(2..2)));
        // Typing at a place itself keeps the later ones right.
        assert_eq!(shifted(from_ref(&(6..6)), 3, 1), from_ref(&(7..7)));
    }
}
