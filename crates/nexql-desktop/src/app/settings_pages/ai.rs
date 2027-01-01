//! The AI assistant settings page: pick a provider, add its key, choose a
//! model, test it. The flow is the VS Code extension's AI Settings.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window,
    anchored, deferred, div, prelude::FluentBuilder as _,
};
use nexql_ai::{AiProviderKind, Wire};
use nexql_state::PrivacyMode;

use super::{parse_budget, valid_env_name};
use crate::app::NexqlDesktopApp;
use crate::app::ai_setup::{key_status, model_meta};
use crate::app::ui::{Btn, RADIUS, TextScale as _};

impl NexqlDesktopApp {
    /// Switches provider, keeping the model last used with each one.
    pub(in crate::app) fn pick_ai_provider(
        &mut self,
        kind: AiProviderKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.env.settings.ai.kind != kind {
            self.env.settings.ai = self.env.settings.ai.switched_to(kind);
            self.ai_setup.reset_for_provider();
            self.ai_setup
                .key_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.sync_ai_form(window, cx);
        self.save_settings();
        self.scan_ai_keys(cx);
        if kind.needs_sign_in() {
            self.scan_nexql_session(cx);
        }
        cx.notify();
    }

    /// Puts the saved AI settings into the page's fields.
    pub(in crate::app) fn sync_ai_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ai = self.env.settings.ai.clone();
        let form = &self.settings_form;
        let pairs = [
            (form.ai_model.clone(), ai.model),
            (form.ai_base_url.clone(), ai.base_url),
            (form.ai_key_env.clone(), ai.api_key_env),
            (form.ai_budget.clone(), format!("{}", ai.monthly_budget_usd)),
        ];
        for (input, value) in pairs {
            Self::set_form_value(&input, value, window, cx);
        }
    }

    /// Whether the AI fields differ from what is saved.
    fn ai_form_dirty(&self, cx: &App) -> bool {
        let ai = &self.env.settings.ai;
        let form = &self.settings_form;
        let budget_changed = parse_budget(&self.form_value(&form.ai_budget, cx))
            .map_or(true, |b| (b - ai.monthly_budget_usd).abs() > f64::EPSILON);
        self.form_value(&form.ai_model, cx) != ai.model
            || self.form_value(&form.ai_base_url, cx) != ai.base_url
            || self.form_value(&form.ai_key_env, cx) != ai.api_key_env
            || budget_changed
    }

    fn reset_ai_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_ai_form(window, cx);
        cx.notify();
    }

    fn save_ai_form(&mut self, cx: &mut Context<Self>) {
        let model = self.form_value(&self.settings_form.ai_model, cx);
        let base_url = self.form_value(&self.settings_form.ai_base_url, cx);
        let key_env = self.form_value(&self.settings_form.ai_key_env, cx);
        let budget = match parse_budget(&self.form_value(&self.settings_form.ai_budget, cx)) {
            Ok(budget) => budget,
            Err(why) => {
                self.settings_note = why;
                cx.notify();
                return;
            }
        };
        let kind = self.env.settings.ai.kind;
        if kind != AiProviderKind::Offline && model.is_empty() {
            self.settings_note = "Enter a model id, or pick one from the list.".into();
        } else if kind == AiProviderKind::Custom && base_url.is_empty() {
            self.settings_note =
                "Enter the server's URL, for example http://localhost:8000/v1.".into();
        } else if !kind.is_cli()
            && !base_url.is_empty()
            && !(base_url.starts_with("https://") || base_url.starts_with("http://"))
        {
            self.settings_note = "The URL must start with https:// or http://.".into();
        } else if !kind.is_cli()
            && !kind.is_local()
            && kind != AiProviderKind::Custom
            && base_url.starts_with("http://")
        {
            self.settings_note =
                "Cloud providers need an https:// URL so the key is never sent in clear text."
                    .into();
        } else if !key_env.is_empty() && !valid_env_name(&key_env) {
            self.settings_note = "That field takes the NAME of an environment variable (letters, digits, _), never the key itself. Paste the key in the API key box above.".into();
        } else {
            let mut config = self.env.settings.ai.clone();
            config.model = model;
            config.base_url = base_url;
            config.api_key_env = key_env;
            config.monthly_budget_usd = budget;
            self.settings_note = match self.host_set_ai_config(config, cx) {
                Ok(()) => "AI settings saved.".into(),
                Err(why) => format!("Could not save settings: {why}"),
            };
        }
        cx.notify();
    }

    /// Uses `model` right away.
    pub(in crate::app) fn choose_ai_model(
        &mut self,
        model: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut config = self.env.settings.ai.clone();
        config
            .last_models
            .insert(config.kind.id().into(), model.clone());
        config.model = model;
        if let Err(why) = self.host_set_ai_config(config, cx) {
            self.settings_note = format!("Could not save settings: {why}");
        }
        self.ai_setup.model_menu_open = false;
        self.sync_ai_form(window, cx);
        cx.notify();
    }

    fn render_note(&self, note: &Option<(bool, String)>) -> Option<AnyElement> {
        let (good, text) = note.as_ref()?;
        Some(
            h_flex()
                .gap_1p5()
                .items_start()
                .child(
                    div().pt(zpx(2.)).child(
                        Icon::new(if *good {
                            LucideIcon::Check
                        } else {
                            LucideIcon::CircleX
                        })
                        .size(zpx(13.))
                        .text_color(self.c(if *good {
                            self.palette.ok
                        } else {
                            self.palette.err
                        })),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_small()
                        .text_color(self.c(if *good {
                            self.palette.fg1
                        } else {
                            self.palette.err
                        }))
                        .child(text.clone()),
                )
                .into_any_element(),
        )
    }

    fn field_row(
        &self,
        label: &'static str,
        hint: Option<&'static str>,
        input: &Entity<gpui_kit::component::input::InputState>,
    ) -> gpui_kit::Div {
        v_flex()
            .w_full()
            .gap_1()
            .child(
                div()
                    .text_small()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.c(self.palette.fg1))
                    .child(label),
            )
            .child(Input::new(input).aria_label(label).small())
            .when_some(hint, |el, h| el.child(self.muted(h)))
    }

    /// Left master-detail rail: every provider grouped by where it runs. The
    /// dot says whether it can answer now; hovering says why.
    fn render_provider_picker(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let ai = &self.env.settings.ai;
        let group_of = |k: AiProviderKind| match k {
            k if k.needs_sign_in() => 0,
            k if k.is_cli() => 1,
            k if k.needs_key() => 2,
            _ => 3,
        };
        let mut out = v_flex()
            .w(zpx(208.))
            .flex_shrink_0()
            .p_2()
            .gap_0p5()
            .border_r_1()
            .border_color(self.c(self.palette.border));
        for (group, title) in ["NEXQL", "CLI AGENTS", "CLOUD APIS", "LOCAL & OTHER"]
            .into_iter()
            .enumerate()
        {
            out = out.child(
                div()
                    .px_2()
                    .pt(if group == 0 { zpx(2.) } else { zpx(10.) })
                    .pb_1()
                    .text_label()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(self.c(self.palette.fg_muted))
                    .child(title),
            );
            for (idx, kind) in AiProviderKind::ALL.into_iter().enumerate() {
                if group_of(kind) != group {
                    continue;
                }
                let selected = ai.kind == kind;
                let (status, ready) = key_status(&self.ai_setup, ai, kind);
                let hover = self.hover_bg();
                out = out.child(
                    h_flex()
                        .id(("ai-prov", idx))
                        .control(
                            Role::RadioButton,
                            format!("{}, {status}", kind.short_label()),
                        )
                        .aria_toggled(selected.into())
                        .gap_2()
                        .items_center()
                        .px_2()
                        .py_1p5()
                        .rounded(zpx(RADIUS))
                        .text_small()
                        .cursor_pointer()
                        .when(selected, |el| {
                            el.bg(self.selected_bg())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(self.c(self.palette.accent))
                        })
                        .when(!selected, |el| {
                            el.text_color(self.c(if ready {
                                self.palette.fg0
                            } else {
                                self.palette.fg_muted
                            }))
                            .hover(move |s| s.bg(hover))
                        })
                        .child(self.dot(
                            self.c(if ready {
                                self.palette.ok
                            } else {
                                self.palette.fg_muted
                            }),
                            6.,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(kind.short_label()),
                        )
                        .tooltip(move |window, cx| Tooltip::new(status).build(window, cx))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_ai_provider(kind, window, cx)
                        })),
                );
            }
        }
        out
    }

    fn render_key_block(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let ai = &self.env.settings.ai;
        let kind = ai.kind;
        let setup = &self.ai_setup;
        let saved = setup.saved_keys.get(&kind).copied();
        let env_name = if ai.api_key_env.is_empty() {
            kind.default_api_key_env()
        } else {
            ai.api_key_env.as_str()
        };
        let from_env = !env_name.is_empty() && std::env::var_os(env_name).is_some();
        let typed = !self.ai_setup.key_input.read(cx).value().trim().is_empty();
        let key_url = kind.key_url();
        let status_line = match (saved, from_env) {
            (Some(home), _) => Some((true, format!("A key is saved in {}.", home.label()))),
            (None, true) => Some((true, format!("Using the key in ${env_name}."))),
            (None, false) if kind == AiProviderKind::Custom => Some((
                true,
                "No key set. Most local servers do not need one.".into(),
            )),
            (None, false) => Some((
                false,
                "No key yet. Paste one below to use this provider.".into(),
            )),
        };
        v_flex()
            .w_full()
            .gap_1p5()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_small()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(self.c(self.palette.fg1))
                            .child("API key"),
                    )
                    .when(saved.is_some(), |el| {
                        el.child(
                            self.button("ai-key-remove", "Remove key", Btn::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| this.remove_ai_key(cx))),
                        )
                    })
                    .when(!key_url.is_empty(), |el| {
                        el.child(
                            self.button("ai-key-get", "Get a key", Btn::Ghost)
                                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(key_url))),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&setup.key_input)
                                .aria_label("API key")
                                .small()
                                .mask_toggle(),
                        ),
                    )
                    .child(
                        self.button(
                            "ai-key-save",
                            if setup.saving_key {
                                "Saving…"
                            } else {
                                "Save key"
                            },
                            if typed && !setup.saving_key {
                                Btn::Primary
                            } else {
                                Btn::Disabled
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save_ai_key(cx))),
                    ),
            )
            .when_some(
                self.render_note(&setup.key_note)
                    .or_else(|| self.render_note(&status_line)),
                |el, n| el.child(n),
            )
            .child(self.muted("Stored in your OS keyring, never in settings.json or logs."))
    }

    /// NexQL AI has no key to paste: free users sign in with GitHub, paid
    /// users with their license key. The gateway keeps the monthly allowance.
    fn render_nexql_account_block(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let account = &self.ai_setup.nexql;
        let row = |text: &'static str| {
            h_flex().w_full().gap_3().items_start().child(
                div()
                    .w(zpx(170.))
                    .flex_shrink_0()
                    .pt(zpx(4.))
                    .text_small()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.c(self.palette.fg1))
                    .child(text),
            )
        };
        let hint = |text: &'static str| div().w_full().child(self.muted(text));
        let column = || v_flex().flex_1().min_w_0().gap_1p5();

        if let Some(who) = &account.who {
            let status = (true, format!("Signed in as {who}"));
            return v_flex().child(
                row("Account")
                    .child(
                        column()
                            .pt(zpx(4.))
                            .when_some(self.render_note(&Some(status)), |el, n| el.child(n))
                            .when_some(account.allowance.clone(), |el, left| {
                                el.child(self.muted(left))
                            }),
                    )
                    .child(
                        self.button("nexql-ai-sign-out", "Sign out", Btn::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| this.nexql_sign_out(cx))),
                    ),
            );
        }

        let note = self.render_note(&account.note);
        if account.github.is_some() {
            return v_flex()
                .child(row("Account").child(column().child(self.render_github_wait(cx))));
        }

        let typed = !self.ai_setup.key_input.read(cx).value().trim().is_empty();
        v_flex()
            .gap_3()
            .when_some(note, |el, n| {
                el.child(row("Account").child(column().pt(zpx(4.)).child(n)))
            })
            .child(
                row("Free").child(
                    column()
                        .child(
                            h_flex().child(
                                self.icon_label_button(
                                    "nexql-ai-github",
                                    LucideIcon::Github,
                                    "Sign in with GitHub",
                                    if account.busy {
                                        Btn::Disabled
                                    } else {
                                        Btn::Primary
                                    },
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.nexql_sign_in_github(cx)),
                                ),
                            ),
                        )
                        .child(hint(
                            "Free models with a monthly allowance. No card and no API key. NexQL sees only your public GitHub profile.",
                        )),
                ),
            )
            .child(
                row("License key").child(
                    column()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_3()
                                .items_center()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&self.ai_setup.key_input)
                                            .aria_label("NexQL license key")
                                            .small()
                                            .mask_toggle(),
                                    ),
                                )
                                .child(
                                    self.button(
                                        "nexql-ai-license",
                                        if account.busy { "Signing in…" } else { "Sign in" },
                                        if typed && !account.busy {
                                            Btn::Primary
                                        } else {
                                            Btn::Disabled
                                        },
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| this.nexql_sign_in_license(cx),
                                    )),
                                ),
                        )
                        .child(hint(
                            "For Sponsor and Singularity plans. The session is stored in your OS keyring, never in settings.json or logs.",
                        )),
                ),
            )
    }

    /// The code to give GitHub, shown until the sign-in is approved there.
    fn render_github_wait(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let accent = self.palette.accent;
        let panel = v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded(zpx(8.))
            .border_1()
            .border_color(self.ca(accent, 0.35))
            .bg(self.ca(accent, 0.06));
        let cancel = self
            .button("nexql-ai-github-cancel", "Cancel", Btn::Ghost)
            .on_click(cx.listener(|this, _, _, cx| this.nexql_cancel_github(cx)));
        let waiting = |text: &'static str| {
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .child(self.step_spinner())
                .child(div().flex_1().min_w_0().child(self.muted(text)))
        };
        let Some((code, uri)) = self.ai_setup.nexql.code.clone() else {
            return panel.child(waiting("Asking GitHub for a code…").child(cancel));
        };
        panel
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(self.c(self.palette.fg0))
                            .child("Paste this code on GitHub"),
                    )
                    .child(self.muted(
                        "It is already on your clipboard, and the page is open in your browser.",
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .px_4()
                            .py_1p5()
                            .rounded(zpx(6.))
                            .border_1()
                            .border_color(self.c(self.palette.border))
                            .bg(self.c(self.palette.bg0))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(zpx(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(self.c(self.palette.fg0))
                            .child(code),
                    )
                    .child(
                        self.icon_label_button(
                            "nexql-ai-github-copy",
                            LucideIcon::Copy,
                            "Copy again",
                            Btn::Ghost,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.copy_nexql_code(cx))),
                    )
                    .child(
                        self.icon_label_button(
                            "nexql-ai-github-open",
                            LucideIcon::ExternalLink,
                            "Open GitHub",
                            Btn::Ghost,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&uri))),
                    ),
            )
            .child(waiting("Waiting for you to approve it on GitHub…").child(cancel))
    }

    fn render_model_block(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let ai = &self.env.settings.ai;
        let kind = ai.kind;
        let setup = &self.ai_setup;
        let raw_query = setup
            .settings_model_search
            .read(cx)
            .value()
            .trim()
            .to_string();
        let query = raw_query.to_lowercase();
        let fetched = setup.models.get(&kind);
        let pool: Vec<String> = match fetched {
            Some(models) => models.clone(),
            None => kind
                .suggested_models()
                .iter()
                .map(|m| m.to_string())
                .collect(),
        };
        let total = pool.len();
        let shown: Vec<String> = pool
            .into_iter()
            .filter(|m| {
                if query.is_empty() {
                    return true;
                }
                let meta = model_meta(kind, Some(m.as_str()));
                let text = format!(
                    "{} {} {}",
                    m.to_lowercase(),
                    meta.title.to_lowercase(),
                    meta.subtitle.unwrap_or("").to_lowercase()
                );
                query.split_whitespace().all(|word| text.contains(word))
            })
            .collect();
        let source_label = if fetched.is_some() {
            format!("From provider · {total}")
        } else if total > 0 {
            "Suggested".into()
        } else {
            "Type a custom model id".into()
        };
        let active_id = if ai.model.is_empty() {
            kind.default_model()
        } else {
            ai.model.as_str()
        };
        let active_meta = model_meta(kind, Some(active_id));
        let hover = self.hover_bg();
        let trigger = h_flex()
            .id("ai-model-combo")
            .control(Role::Button, format!("Model: {}", active_meta.title))
            .aria_expanded(setup.model_menu_open)
            .flex_1()
            .min_w_0()
            .h(zpx(28.))
            .px_2p5()
            .gap_2()
            .items_center()
            .rounded(zpx(RADIUS))
            .border_1()
            .border_color(self.c(if setup.model_menu_open {
                self.palette.accent
            } else {
                self.palette.border_strong
            }))
            .bg(self.c(self.palette.bg0))
            .cursor_pointer()
            .when(!setup.model_menu_open, |el| el.hover(move |s| s.bg(hover)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_small()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.c(self.palette.fg0))
                    .child(active_meta.title),
            )
            .when_some(active_meta.badge, |el, badge| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(zpx(8.))
                        .bg(self.ca(self.palette.fg_muted, 0.14))
                        .text_label()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(self.c(self.palette.fg1))
                        .child(badge),
                )
            })
            .child(
                Icon::new(if setup.model_menu_open {
                    LucideIcon::ChevronUp
                } else {
                    LucideIcon::ChevronDown
                })
                .size(zpx(13.))
                .text_color(self.c(self.palette.fg_muted)),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                let open = !this.ai_setup.model_menu_open;
                this.ai_setup.model_menu_open = open;
                if open {
                    this.ai_setup.settings_model_scroll = ScrollHandle::new();
                    let search = this.ai_setup.settings_model_search.clone();
                    search.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                        input.focus(window, cx);
                    });
                }
                cx.notify();
            }));

        let mut combo_wrap = v_flex().relative().flex_1().min_w_0().child(trigger);

        if setup.model_menu_open {
            let show_custom = !raw_query.is_empty()
                && !raw_query.contains(' ')
                && !shown.iter().any(|m| m == &raw_query);
            let mut rows = v_flex()
                .id("ai-settings-model-list")
                .w_full()
                .p_0p5()
                .gap_0()
                .overflow_y_scroll()
                .track_scroll(&setup.settings_model_scroll)
                .vertical_scrollbar(&setup.settings_model_scroll)
                .max_h(zpx(220.));
            if shown.is_empty() && !show_custom {
                rows = rows.child(
                    div()
                        .px_2()
                        .py_1p5()
                        .child(self.muted("No matching models.")),
                );
            }
            for (idx, model) in shown.into_iter().enumerate() {
                let active = model == ai.model;
                let meta = model_meta(kind, Some(&model));
                let has_sub = meta.subtitle.is_some();
                let pick = model.clone();
                let hover = self.hover_bg();
                rows = rows.child(
                    h_flex()
                        .id(("ai-model-chip", idx))
                        .control(Role::RadioButton, model.clone())
                        .aria_toggled(active.into())
                        .px_2()
                        .py_1()
                        .pr_3()
                        .gap_2()
                        .items_center()
                        .rounded(zpx(RADIUS))
                        .cursor_pointer()
                        .when(active, |el| el.bg(self.selected_bg()))
                        .when(!active, |el| el.hover(move |s| s.bg(hover)))
                        .child(
                            div()
                                .when(has_sub, |el| el.flex_shrink_0())
                                .when(!has_sub, |el| el.flex_1().min_w_0().truncate())
                                .text_small()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(self.c(self.palette.fg0))
                                .child(meta.title),
                        )
                        .when_some(meta.subtitle, |el, sub| {
                            el.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_label()
                                    .text_color(self.c(self.palette.fg_muted))
                                    .child(sub),
                            )
                        })
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1p5()
                                .items_center()
                                .when_some(meta.badge, |el, badge| {
                                    el.child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded(zpx(8.))
                                            .bg(self.ca(self.palette.fg_muted, 0.14))
                                            .text_label()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(self.c(self.palette.fg1))
                                            .child(badge),
                                    )
                                })
                                .child(div().w(zpx(13.)).flex().justify_center().when(
                                    active,
                                    |el| {
                                        el.child(
                                            Icon::new(LucideIcon::Check)
                                                .size(zpx(13.))
                                                .text_color(self.c(self.palette.accent)),
                                        )
                                    },
                                )),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_ai_model(pick.clone(), window, cx)
                        })),
                );
            }
            if show_custom {
                let pick = raw_query.clone();
                let hover = self.hover_bg();
                rows = rows.child(
                    h_flex()
                        .id("ai-model-custom")
                        .control(Role::RadioButton, format!("Use custom model {raw_query}"))
                        .aria_toggled(false.into())
                        .px_2()
                        .py_1()
                        .pr_3()
                        .gap_2()
                        .items_center()
                        .rounded(zpx(RADIUS))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_small()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(self.c(self.palette.fg0))
                                .child(format!("Use \"{raw_query}\"")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_label()
                                .text_color(self.c(self.palette.fg_muted))
                                .child("Custom model id"),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_ai_model(pick.clone(), window, cx)
                        })),
                );
            }
            let dropdown_surface = v_flex()
                .w(zpx(420.))
                .overflow_hidden()
                .rounded(zpx(RADIUS))
                .border_1()
                .border_color(self.c(self.palette.border_strong))
                .bg(self.c(self.palette.bg0))
                .shadow_lg()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.ai_setup.model_menu_open = false;
                    cx.notify();
                }))
                .child(
                    div().p_1().child(
                        Input::new(&setup.settings_model_search)
                            .aria_label("Search models")
                            .small()
                            .cleanable(true),
                    ),
                )
                .child(div().h(zpx(1.)).bg(self.c(self.palette.border)))
                .child(rows);
            combo_wrap = combo_wrap.child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(zpx(8.))
                        .child(div().pt_1().occlude().child(dropdown_surface)),
                )
                .with_priority(1),
            );
        }

        v_flex()
            .w_full()
            .gap_1p5()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_small()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(self.c(self.palette.fg1))
                            .child("Model"),
                    )
                    .child(self.muted(source_label)),
            )
            .child(
                h_flex().gap_2().items_center().child(combo_wrap).child(
                    self.icon_label_button(
                        "ai-fetch-models",
                        LucideIcon::RefreshCw,
                        if setup.fetching_models {
                            "Loading…"
                        } else {
                            "Fetch models"
                        },
                        Btn::Normal,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.fetch_ai_models(cx))),
                ),
            )
            .when_some(self.render_note(&setup.model_note), |el, n| el.child(n))
    }

    pub(in crate::app) fn render_ai_settings_section(
        &self,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let ai = &self.env.settings.ai;
        let kind = ai.kind;
        let strict = self.env.settings.privacy == PrivacyMode::HipaaStrict;
        let setup = &self.ai_setup;
        let (status, ready) = key_status(setup, ai, kind);

        let spent = self.ai.budget.spent_usd;
        let mut detail = v_flex().flex_1().min_w_0().p_4().gap_3();

        // Provider header bar: name + blurb on left, status pill + test button on right.
        detail = detail.child(
            h_flex()
                .w_full()
                .gap_3()
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_ui()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(self.c(self.palette.fg0))
                                .child(kind.label()),
                        )
                        .child(self.muted(kind.blurb())),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_2()
                        .items_center()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .px_2()
                                .py_0p5()
                                .rounded(zpx(10.))
                                .border_1()
                                .border_color(self.c(self.palette.border))
                                .child(self.dot(
                                    self.c(if ready {
                                        self.palette.ok
                                    } else {
                                        self.palette.fg_muted
                                    }),
                                    6.,
                                ))
                                .child(
                                    div()
                                        .text_label()
                                        .text_color(self.c(self.palette.fg1))
                                        .child(status),
                                ),
                        )
                        .when(kind != AiProviderKind::Offline, |el| {
                            el.child(
                                self.icon_label_button(
                                    "ai-test-conn",
                                    LucideIcon::Zap,
                                    if setup.testing {
                                        "Testing…"
                                    } else {
                                        "Test connection"
                                    },
                                    Btn::Normal,
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.test_ai_connection(cx)),
                                ),
                            )
                        }),
                ),
        );
        if let Some(note) = self.render_note(&setup.test) {
            detail = detail.child(note);
        }
        detail = detail.child(self.divider());

        if kind == AiProviderKind::Offline {
            detail = detail.child(self.muted(
                "The offline advisor needs no setup. It reads the query and plan on this machine and suggests indexes and rewrites. Pick a provider on the left for a chat that can use tools and answer open questions.",
            ));
        } else {
            if kind.needs_sign_in() {
                detail = detail.child(self.render_nexql_account_block(cx));
            } else if kind.needs_key() || kind == AiProviderKind::Custom {
                detail = detail.child(self.render_key_block(cx));
            }
            detail = detail.child(self.render_model_block(cx));
            detail = detail.child(self.divider());
            detail = detail.child(
                h_flex()
                    .id("ai-advanced-toggle")
                    .control(Role::Button, "Advanced")
                    .aria_expanded(setup.show_advanced)
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .child(
                        Icon::new(if setup.show_advanced {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(zpx(13.))
                        .text_color(self.c(self.palette.fg_muted)),
                    )
                    .child(
                        div()
                            .text_small()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(self.c(self.palette.fg1))
                            .child(if kind.is_cli() {
                                "CLI path and advanced"
                            } else if kind.url_editable() {
                                "Server URL and advanced"
                            } else {
                                "Advanced"
                            }),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ai_setup.show_advanced = !this.ai_setup.show_advanced;
                        cx.notify();
                    })),
            );
            if setup.show_advanced || kind == AiProviderKind::Custom {
                detail = detail
                    .child(self.field_row(
                        if kind.is_cli() {
                            "Path to the CLI"
                        } else {
                            "Server URL"
                        },
                        Some(match kind.wire() {
                            Wire::Cli => "The command name, or its full path.",
                            Wire::OpenAiChat => "The base URL or the full /chat/completions URL.",
                            Wire::OpenAiResponses => {
                                "The base URL, /v1, or the full /responses URL. A /chat/completions URL keeps the Chat API."
                            }
                            _ => "Change only for a proxy or gateway.",
                        }),
                        &self.settings_form.ai_base_url,
                    ))
                    .when(kind.needs_key() || kind == AiProviderKind::Custom, |el| {
                        el.child(self.field_row(
                            "Key from environment",
                            Some("Optional. The NAME of a variable, used when no key is saved."),
                            &self.settings_form.ai_key_env,
                        ))
                    });
            }
        }
        detail = detail
            .child(self.divider())
            .child(self.field_row(
                "Monthly budget (USD)",
                Some("Cloud calls stop when it is spent."),
                &self.settings_form.ai_budget,
            ))
            .child(self.muted(format!(
                "Spent this month: ${spent:.2} of ${:.2}.",
                ai.monthly_budget_usd
            )))
            .child(self.render_save_bar(
                "ai",
                self.ai_form_dirty(cx),
                cx,
                |this, _, cx| this.save_ai_form(cx),
                |this, window, cx| this.reset_ai_form(window, cx),
            ));

        let workbench = v_flex()
            .w_full()
            .gap_2()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(self.c(self.palette.fg0))
                            .child("Providers and models"),
                    )
                    .child(self.muted(
                        "Pick a provider, manage its credentials, and choose a model. Prompts pass the privacy boundary before anything leaves this machine.",
                    )),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_stretch()
                    .overflow_hidden()
                    .rounded(zpx(RADIUS + 2.))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .bg(self.c(self.palette.bg1))
                    .child(self.render_provider_picker(cx))
                    .child(detail),
            );

        let profiles: [(&str, &'static str); 3] =
            [("query", "Query"), ("dba", "DBA"), ("full", "Full")];
        let behavior = self
            .section(
                "Behavior",
                "How far NexQL Bot may go on its own. Changes to your data always wait for your approval.",
            )
            .child(self.setting_row(
                "Tools offered to the model",
                "Query is the lightest. DBA adds health checks, locks and index advice. Full adds everything NexQL's MCP server has.",
                self.choice(
                    "ai-tool-profile",
                    &profiles,
                    // `&str` options need a Copy key
                    profiles
                        .iter()
                        .find(|(k, _)| *k == ai.tool_profile)
                        .map_or("full", |(k, _)| *k),
                    cx,
                    |this, profile: &'static str, _, cx| {
                        let mut config = this.env.settings.ai.clone();
                        config.tool_profile = profile.to_string();
                        let _ = this.host_set_ai_config(config, cx);
                    },
                ),
            ))
            .child(self.divider())
            .child(self.setting_row(
                "Steps per question",
                "Most model calls one question may use before NexQL Bot stops and asks.",
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        self.icon_button("ai-steps-down", LucideIcon::Minus, "Fewer", false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut config = this.env.settings.ai.clone();
                                config.agentic_max_steps =
                                    config.agentic_max_steps.saturating_sub(5).max(1);
                                let _ = this.host_set_ai_config(config, cx);
                            })),
                    )
                    .child(
                        div()
                            .w(zpx(34.))
                            .flex()
                            .justify_center()
                            .text_ui()
                            .child(format!("{}", ai.agentic_max_steps)),
                    )
                    .child(
                        self.icon_button("ai-steps-up", LucideIcon::Plus, "More", false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut config = this.env.settings.ai.clone();
                                config.agentic_max_steps = (config.agentic_max_steps + 5).min(500);
                                let _ = this.host_set_ai_config(config, cx);
                            })),
                    ),
            ));

        let cloud = self.section("Cloud models under HIPAA", "A deliberate opt-in, off by default.").child(self.setting_row(
            "Allow cloud providers in HIPAA strict mode",
            if strict {
                "Blocked by default. Allow only if you have a BAA with the provider. Prompts are still scrubbed."
            } else {
                "Applies when privacy mode is HIPAA strict. Standard mode already allows cloud providers."
            },
            self.toggle(
                "ai-cloud-hipaa-btn",
                "Allow cloud models in strict mode",
                ai.allow_cloud_under_hipaa,
                cx,
                |this, allow, _, _| {
                    this.env.settings.ai.allow_cloud_under_hipaa = allow;
                    this.save_settings();
                },
            ),
        ));
        vec![
            workbench.into_any_element(),
            behavior.into_any_element(),
            cloud.into_any_element(),
        ]
    }
}
