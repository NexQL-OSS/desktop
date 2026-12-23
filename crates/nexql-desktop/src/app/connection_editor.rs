//! The connection editor: a dialog with every connection field, grouped the
//! way the VS Code extension's connection form is. Paste a URL to fill the
//! fields, pick a platform for sensible defaults, test, then save. The
//! password goes to the keyring and never into `config.toml`.

use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::{tpx, zpx};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::Escape as InputEscape;
use gpui_kit::component::{Icon, Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    Context, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, relative,
};

use super::NexqlDesktopApp;
use super::bot_marks::BotSurface;
use super::connection_form::{
    ACCESS_MODES, ENVIRONMENTS, POOLER_MODES, PROXY_KINDS, PlatformPreset, SSL_MODES,
};
use super::ui::{Btn, CARD_RADIUS, TextScale as _};
use crate::cloud_login::{self, SignIn};
use gpui_kit::Entity;
use gpui_kit::component::input::InputState;

type Chip = gpui_kit::Stateful<gpui_kit::Div>;

impl NexqlDesktopApp {
    /// A labelled input.
    fn conn_field(&self, label: &'static str, input: &Entity<InputState>) -> gpui_kit::Div {
        v_flex()
            .gap_1()
            .flex_1()
            .min_w_0()
            .child(self.label(label))
            .child(Input::new(input).small().aria_label(label))
    }

    /// Folders already in use that start like what is typed, as pills that
    /// fill the Folder field. Parent folders count too, so `prod` is offered
    /// when only `prod/eu` exists.
    fn folder_suggestions(&self, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let typed = self
            .conn_form
            .group_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let mut known: std::collections::BTreeSet<String> = Default::default();
        for folder in self.profile_groups.values() {
            let mut path = String::new();
            for segment in folder.split('/') {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(segment);
                known.insert(path.clone());
            }
        }
        let matches: Vec<String> = known
            .into_iter()
            .filter(|f| {
                let lower = f.to_lowercase();
                lower != typed && lower.starts_with(&typed)
            })
            .take(8)
            .collect();
        if matches.is_empty() {
            return None;
        }
        let hover = self.hover_bg();
        let mut row = h_flex().gap_1().flex_wrap().items_center();
        for (idx, folder) in matches.into_iter().enumerate() {
            let pick = folder.clone();
            row = row.child(
                h_flex()
                    .id(("conn-folder-pick", idx))
                    .control(Role::Button, format!("Folder {folder}"))
                    .h(zpx(22.))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded(zpx(11.))
                    .cursor_pointer()
                    .text_xs()
                    .bg(self.ca(self.palette.fg0, 0.06))
                    .text_color(self.c(self.palette.fg1))
                    .hover(move |s| s.bg(hover))
                    .child(
                        Icon::new(LucideIcon::Folder)
                            .size(zpx(11.))
                            .text_color(self.c(self.palette.fg_muted)),
                    )
                    .child(folder)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let text = pick.clone();
                        this.conn_form
                            .group_input
                            .update(cx, |state, cx| state.set_value(text, window, cx));
                        cx.notify();
                    })),
            );
        }
        Some(row)
    }

    /// A rounded pill for one choice among several.
    fn conn_choice(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        on: bool,
    ) -> Chip {
        let hover = self.hover_bg();
        let label = label.into();
        h_flex()
            .id(id)
            .control(Role::RadioButton, label.clone())
            .aria_toggled(on.into())
            .h(zpx(28.))
            .px_3()
            .items_center()
            .flex_shrink_0()
            .rounded(zpx(14.))
            .cursor_pointer()
            .text_small()
            .whitespace_nowrap()
            .when(on, |el| {
                el.bg(self.ca(self.palette.accent, 0.2))
                    .text_color(self.c(self.palette.accent))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
            })
            .when(!on, |el| {
                el.bg(self.ca(self.palette.fg0, 0.06))
                    .text_color(self.c(self.palette.fg1))
                    .hover(move |s| s.bg(hover))
            })
            .child(label)
    }

    /// A card whose header folds its body away. `summary` is shown while it
    /// is closed so the choice stays visible.
    fn conn_fold(
        &self,
        id: &'static str,
        icon: LucideIcon,
        title: &'static str,
        summary: String,
        open: bool,
    ) -> (gpui_kit::Stateful<gpui_kit::Div>, gpui_kit::Div) {
        let hover = self.hover_bg();
        let head = h_flex()
            .id(id)
            .control(Role::Button, title)
            .aria_expanded(open)
            .h(zpx(40.))
            .px_3()
            .gap_2()
            .items_center()
            .rounded(zpx(12.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(
                Icon::new(if open {
                    LucideIcon::ChevronDown
                } else {
                    LucideIcon::ChevronRight
                })
                .size(zpx(14.))
                .text_color(self.c(self.palette.fg_muted)),
            )
            .child(
                Icon::new(icon)
                    .size(zpx(15.))
                    .text_color(self.c(self.palette.accent)),
            )
            .child(
                div()
                    .text_ui()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(title),
            )
            .child(div().flex_1())
            .when(!open, |el| el.child(self.muted(summary)));
        let body = v_flex().gap_2().px_3().pb_3();
        (head, body)
    }

    pub(super) fn render_connection_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = &self.conn_form;
        let editing = form.editing_profile.clone();
        let title = match &editing {
            Some(name) => format!("Edit {name}"),
            None => "New connection".to_string(),
        };

        // Where it runs: platform presets and URL paste.
        let mut presets = h_flex().flex_wrap().gap_1p5();
        for (idx, preset) in PlatformPreset::ALL.into_iter().enumerate() {
            presets = presets.child(
                self.conn_choice(("conn-preset", idx), preset.label(), form.preset == preset)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_platform_preset(preset, window, cx);
                    })),
            );
        }
        let start = v_flex()
            .gap_2()
            .child(self.label("Platform"))
            .child(presets)
            .child(self.muted(form.preset.hint()))
            .child(
                v_flex()
                    .gap_1()
                    .pt_1()
                    .child(self.label("Paste a connection URL (optional)"))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div().flex_1().child(
                                    Input::new(&form.url_paste_input)
                                        .aria_label("Connection URL")
                                        .small(),
                                ),
                            )
                            .child(
                                self.button("conn-apply-url", "Fill fields", Btn::Normal)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_url_to_form(window, cx);
                                    })),
                            ),
                    ),
            );

        // Sign-in method (password or cloud IAM token).
        let mut sign_in_choices = h_flex().flex_wrap().gap_1p5();
        let mut choices: Vec<SignIn> = SignIn::CHOICES.to_vec();
        if form.sign_in == SignIn::Custom || form.custom_password_command.is_some() {
            choices.push(SignIn::Custom);
        }
        for (idx, choice) in choices.into_iter().enumerate() {
            sign_in_choices = sign_in_choices.child(
                self.conn_choice(("conn-signin", idx), choice.label(), form.sign_in == choice)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.conn_form.sign_in = choice;
                        if choice.is_cloud() && !cloud_login::is_tls(&this.conn_form.sslmode) {
                            this.conn_form.sslmode = "require".into();
                            this.conn_form.ssl_section_open = true;
                        }
                        cx.notify();
                    })),
            );
        }
        let sign_in_block = v_flex()
            .gap_2()
            .child(self.label("Sign-in"))
            .child(sign_in_choices)
            .when(form.sign_in == SignIn::Password, |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(self.label("Password"))
                        .child(
                            Input::new(&form.password_input)
                                .aria_label("Password")
                                .small(),
                        )
                        .child(self.muted(if editing.is_some() {
                            "Leave blank to keep the saved password. Stored in your keyring."
                        } else {
                            "Stored in your keyring, never in the config file."
                        })),
                )
            })
            .when(form.sign_in == SignIn::AwsIam, |el| {
                el.child(
                    h_flex()
                        .gap_3()
                        .child(self.conn_field("AWS region (optional)", &form.aws_region_input))
                        .child(self.conn_field("AWS profile (optional)", &form.aws_profile_input)),
                )
                .child(self.muted(form.sign_in.hint()))
            })
            .when(
                matches!(
                    form.sign_in,
                    SignIn::AzureEntra | SignIn::GoogleIam | SignIn::Custom
                ),
                |el| el.child(self.muted(form.sign_in.hint())),
            );

        // The server itself.
        let server = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(if editing.is_some() {
                        v_flex().gap_1().flex_1().child(self.label("Name")).child(
                            div()
                                .h(zpx(28.))
                                .flex()
                                .items_center()
                                .text_ui()
                                .child(editing.clone().unwrap_or_default()),
                        )
                    } else {
                        self.conn_field("Name", &form.name_input)
                    })
                    .child(self.conn_field("Folder (optional)", &form.group_input)),
            )
            .children(self.folder_suggestions(cx))
            .child(self.conn_field("Tags (optional, comma-separated)", &form.tags_input))
            .child(
                h_flex()
                    .gap_3()
                    .child(self.conn_field("Host", &form.host_input))
                    .child(
                        div().w(zpx(110.)).flex_shrink_0().child(
                            v_flex()
                                .gap_1()
                                .child(self.label("Port"))
                                .child(Input::new(&form.port_input).aria_label("Port").small()),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(self.conn_field("Database", &form.database_input))
                    .child(self.conn_field("User", &form.username_input)),
            )
            .child(sign_in_block);

        // Safety: environment and access mode.
        let mut env = self.kit().segmented();
        for (idx, (value, label)) in ENVIRONMENTS.iter().enumerate() {
            let value = (*value).to_string();
            env = env.child(
                self.kit()
                    .segment(("conn-env", idx), *label, form.environment == value)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.conn_form.environment = value.clone();
                        cx.notify();
                    })),
            );
        }
        let mut access = self.kit().segmented();
        for (idx, (value, label)) in ACCESS_MODES.iter().enumerate() {
            let value = (*value).to_string();
            access = access.child(
                self.kit()
                    .segment(("conn-access", idx), *label, form.access_mode == value)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.conn_form.access_mode = value.clone();
                        cx.notify();
                    })),
            );
        }
        let pooled = matches!(form.preset, PlatformPreset::Neon | PlatformPreset::Supabase);
        let safety = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_6()
                    .flex_wrap()
                    .child(v_flex().gap_1().child(self.label("Environment")).child(env))
                    .child(v_flex().gap_1().child(self.label("Access")).child(access)),
            )
            .child(self.muted(match form.access_mode.as_str() {
                "read" => "Read-only blocks every statement that changes data.",
                "admin" => "Admin allows schema changes and role management. Use with care.",
                _ => "Read / Write allows data changes after the usual checks.",
            }))
            .when(pooled, |el| {
                let mut pooler = self.kit().segmented();
                for (idx, (value, label)) in POOLER_MODES.iter().enumerate() {
                    let value = (*value).to_string();
                    pooler = pooler.child(
                        self.kit()
                            .segment(("conn-pooler", idx), *label, form.pooler_mode == value)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.conn_form.pooler_mode = value.clone();
                                cx.notify();
                            })),
                    );
                }
                el.child(
                    v_flex()
                        .gap_1()
                        .child(self.label("Pooler mode"))
                        .child(pooler),
                )
            });

        // SSL / TLS.
        let ssl_summary = SSL_MODES
            .iter()
            .find(|(value, _)| *value == form.sslmode)
            .map(|(_, label)| (*label).to_string())
            .unwrap_or_default();
        let (ssl_head, ssl_body) = self.conn_fold(
            "conn-fold-ssl",
            LucideIcon::Shield,
            "SSL / TLS",
            ssl_summary,
            form.ssl_section_open,
        );
        let ssl_head = ssl_head.on_click(cx.listener(|this, _, _, cx| {
            this.conn_form.ssl_section_open = !this.conn_form.ssl_section_open;
            cx.notify();
        }));
        let mut modes = h_flex().flex_wrap().gap_1p5();
        for (idx, (value, label)) in SSL_MODES.iter().enumerate() {
            let value = (*value).to_string();
            modes = modes.child(
                self.conn_choice(("conn-ssl", idx), *label, form.sslmode == value)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.conn_form.sslmode = value.clone();
                        cx.notify();
                    })),
            );
        }
        let ssl = v_flex().child(ssl_head).when(form.ssl_section_open, |el| {
            el.child(
                ssl_body
                    .child(self.label("Mode"))
                    .child(modes)
                    .child(
                        h_flex()
                            .gap_3()
                            .child(self.conn_field("CA certificate", &form.sslrootcert_input)),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(self.conn_field("Client certificate", &form.sslcert_input))
                            .child(self.conn_field("Client key", &form.sslkey_input)),
                    ),
            )
        });

        // SSH tunnel.
        let ssh_summary = if form.ssh_enabled { "On" } else { "Off" }.to_string();
        let (ssh_head, ssh_body) = self.conn_fold(
            "conn-fold-ssh",
            LucideIcon::Cable,
            "SSH tunnel",
            ssh_summary,
            form.ssh_section_open,
        );
        let ssh_head = ssh_head.on_click(cx.listener(|this, _, _, cx| {
            this.conn_form.ssh_section_open = !this.conn_form.ssh_section_open;
            cx.notify();
        }));
        let ssh = v_flex().child(ssh_head).when(form.ssh_section_open, |el| {
            el.child(
                ssh_body
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                self.kit()
                                    .switch(
                                        "conn-ssh-switch",
                                        "Connect through SSH",
                                        form.ssh_enabled,
                                        false,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.conn_form.ssh_enabled = !this.conn_form.ssh_enabled;
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_ui().child("Connect through an SSH bastion")),
                    )
                    .when(form.ssh_enabled, |el| {
                        el.child(
                            h_flex()
                                .gap_3()
                                .child(self.conn_field("SSH host", &form.ssh_host_input))
                                .child(
                                    div().w(zpx(110.)).flex_shrink_0().child(
                                        v_flex().gap_1().child(self.label("SSH port")).child(
                                            Input::new(&form.ssh_port_input)
                                                .aria_label("SSH port")
                                                .small(),
                                        ),
                                    ),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .child(self.conn_field("SSH user", &form.ssh_user_input))
                                .child(self.conn_field("Private key", &form.ssh_key_input)),
                        )
                        .child(
                            h_flex().gap_3().child(
                                self.conn_field("Jump host (optional)", &form.ssh_jump_input),
                            ),
                        )
                    }),
            )
        });

        // Proxy.
        let proxy_summary = if form.proxy_enabled {
            PROXY_KINDS
                .iter()
                .find(|(value, _)| *value == form.proxy_kind)
                .map(|(_, label)| (*label).to_string())
                .unwrap_or_else(|| "On".to_string())
        } else {
            "Off".to_string()
        };
        let (proxy_head, proxy_body) = self.conn_fold(
            "conn-fold-proxy",
            LucideIcon::Globe,
            "Proxy",
            proxy_summary,
            form.proxy_section_open,
        );
        let proxy_head = proxy_head.on_click(cx.listener(|this, _, _, cx| {
            this.conn_form.proxy_section_open = !this.conn_form.proxy_section_open;
            cx.notify();
        }));
        let mut proxy_kinds = self.kit().segmented();
        for (idx, (value, label)) in PROXY_KINDS.iter().enumerate() {
            let value = (*value).to_string();
            proxy_kinds = proxy_kinds.child(
                self.kit()
                    .segment(("conn-proxy-kind", idx), *label, form.proxy_kind == value)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.conn_form.proxy_kind = value.clone();
                        cx.notify();
                    })),
            );
        }
        let proxy_hint = if form.ssh_enabled {
            "The proxy carries the SSH connection. Proxy password is stored in your keyring."
        } else if editing.is_some() && form.proxy_credential_provider.is_some() {
            "Leave proxy password blank to keep the saved one. Stored in your keyring."
        } else {
            "Leave port blank for 1080 (SOCKS5) or 8080 (HTTP). Proxy password is stored in your keyring."
        };
        let proxy = v_flex()
            .child(proxy_head)
            .when(form.proxy_section_open, |el| {
                el.child(
                    proxy_body
                        .child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                .child(
                                    self.kit()
                                        .switch(
                                            "conn-proxy-switch",
                                            "Connect through a proxy",
                                            form.proxy_enabled,
                                            false,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.conn_form.proxy_enabled =
                                                !this.conn_form.proxy_enabled;
                                            cx.notify();
                                        })),
                                )
                                .child(div().text_ui().child("Connect through a proxy")),
                        )
                        .when(form.proxy_enabled, |el| {
                            el.child(
                                v_flex()
                                    .gap_1()
                                    .child(self.label("Type"))
                                    .child(proxy_kinds),
                            )
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(self.conn_field("Proxy host", &form.proxy_host_input))
                                    .child(
                                        div().w(zpx(130.)).flex_shrink_0().child(
                                            v_flex().gap_1().child(self.label("Proxy port")).child(
                                                Input::new(&form.proxy_port_input)
                                                    .aria_label("Proxy port")
                                                    .small(),
                                            ),
                                        ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(self.conn_field(
                                        "Proxy user (optional)",
                                        &form.proxy_user_input,
                                    ))
                                    .child(self.conn_field(
                                        "Proxy password (optional)",
                                        &form.proxy_password_input,
                                    )),
                            )
                            .child(self.muted(proxy_hint))
                        }),
                )
            });

        // Limits.
        let limits_summary = match (
            form.max_rows_input.read(cx).value().is_empty(),
            form.statement_timeout_input.read(cx).value().is_empty(),
        ) {
            (true, true) => "None".to_string(),
            _ => "Set".to_string(),
        };
        let (limits_head, limits_body) = self.conn_fold(
            "conn-fold-limits",
            LucideIcon::Gauge,
            "Query limits",
            limits_summary,
            form.limits_section_open,
        );
        let limits_head = limits_head.on_click(cx.listener(|this, _, _, cx| {
            this.conn_form.limits_section_open = !this.conn_form.limits_section_open;
            cx.notify();
        }));
        let limits = v_flex()
            .child(limits_head)
            .when(form.limits_section_open, |el| {
                el.child(
                    limits_body.child(
                        h_flex()
                            .gap_3()
                            .child(self.conn_field("Max rows", &form.max_rows_input))
                            .child(self.conn_field(
                                "Statement timeout (ms)",
                                &form.statement_timeout_input,
                            )),
                    ),
                )
            });

        let section = |content: gpui_kit::Div| {
            content
                .p_4()
                .rounded(zpx(CARD_RADIUS))
                .bg(self.c(self.palette.bg0))
                .border_1()
                .border_color(self.ca(self.palette.fg0, 0.07))
        };
        let folds = v_flex()
            .rounded(zpx(CARD_RADIUS))
            .bg(self.c(self.palette.bg0))
            .border_1()
            .border_color(self.ca(self.palette.fg0, 0.07))
            .p_1()
            .gap_0p5()
            .child(ssl)
            .child(ssh)
            .child(proxy)
            .child(limits);

        let status = form.status_message.as_ref().map(|(is_error, text)| {
            let color = if *is_error {
                self.palette.err
            } else {
                self.palette.ok
            };
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .items_center()
                .rounded(zpx(12.))
                .bg(self.ca(color, 0.12))
                .text_color(self.c(color))
                .text_small()
                .child(
                    Icon::new(if *is_error {
                        LucideIcon::CircleX
                    } else {
                        LucideIcon::CircleCheck
                    })
                    .size(zpx(14.)),
                )
                .child(div().flex_1().min_w_0().child(text.clone()))
        });

        let busy = form.testing || form.saving;
        let save_label = if form.saving {
            "Saving…"
        } else if editing.is_some() {
            "Save changes"
        } else {
            "Save and connect"
        };

        self.dialog_backdrop("conn-backdrop", BotSurface::ConnectionForm, cx)
            .flex()
            .justify_center()
            .items_center()
            .on_click(cx.listener(|this, _, _, cx| this.close_connection_form(cx)))
            .child(
                v_flex()
                    .id("conn-box")
                    .key_context("ConnectionEditor")
                    .w(zpx(660.))
                    .max_w(relative(0.94))
                    .max_h(relative(0.92))
                    .bg(self.c(self.palette.bg1))
                    .rounded(zpx(CARD_RADIUS + 4.))
                    .border_1()
                    .border_color(self.ca(self.palette.fg0, 0.1))
                    .shadow_lg()
                    .overflow_hidden()
                    .capture_action(cx.listener(|this, _: &InputEscape, _, cx| {
                        cx.stop_propagation();
                        this.close_connection_form(cx);
                    }))
                    // Clicks inside must not close the dialog.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .h(zpx(52.))
                            .flex_shrink_0()
                            .px_4()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .size(zpx(28.))
                                    .rounded(zpx(9.))
                                    .bg(self.ca(self.palette.accent, 0.16))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(LucideIcon::Database)
                                            .size(zpx(15.))
                                            .text_color(self.c(self.palette.accent)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(tpx(15.))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .children(self.bot_tag(BotSurface::ConnectionForm))
                            .child(
                                self.icon_button("conn-close", LucideIcon::X, "Close (Esc)", false)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.close_connection_form(cx)
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("conn-scroll")
                            .flex_1()
                            .min_h_0()
                            .scrolls("conn-scroll")
                            .px_4()
                            .pb_4()
                            .gap_3()
                            .child(section(start))
                            .child(section(server))
                            .child(section(safety))
                            .child(folds),
                    )
                    .when_some(status, |el, status| {
                        el.child(div().flex_shrink_0().px_4().pb_2().child(status))
                    })
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_4()
                            .py_3()
                            .gap_2()
                            .items_center()
                            .child(
                                self.kit()
                                    .action(
                                        "conn-test",
                                        Some(LucideIcon::Plug),
                                        if form.testing {
                                            "Testing…"
                                        } else {
                                            "Test connection"
                                        },
                                        if busy { Btn::Disabled } else { Btn::Normal },
                                    )
                                    .when(!busy, |el| {
                                        el.on_click(cx.listener(|this, _, _, cx| {
                                            this.test_connection_form(cx);
                                        }))
                                    }),
                            )
                            .child(div().flex_1())
                            .child(
                                self.kit()
                                    .action("conn-cancel", None, "Cancel", Btn::Ghost)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.close_connection_form(cx)
                                        }),
                                    ),
                            )
                            .child(
                                self.kit()
                                    .action(
                                        "conn-save",
                                        None,
                                        save_label,
                                        if busy { Btn::Disabled } else { Btn::Primary },
                                    )
                                    .when(!busy, |el| {
                                        el.on_click(cx.listener(|this, _, _, cx| {
                                            this.save_connection_form(cx);
                                        }))
                                    }),
                            ),
                    )
                    .children(self.bot_ring(BotSurface::ConnectionForm, CARD_RADIUS + 3.)),
            )
    }

    pub(super) fn close_connection_form(&mut self, cx: &mut Context<Self>) {
        self.conn_form.open = false;
        self.conn_form.editing_profile = None;
        self.conn_form.status_message = None;
        cx.notify();
    }
}
