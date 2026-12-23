//! The Configuration tab: `pg_settings` grouped by category, searchable,
//! with scripts to change a setting and a button to reload the config.

use crate::access::{Control as _, Role};
use crate::kit::zpx;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use nexql_policy::AccessMode;

use super::dba_view::{DbaReply, execute};
use super::object_menu;
use super::ui::TextScale as _;
use super::{NexqlDesktopApp, UiEvent};
use crate::kit::Btn;
use crate::server_config::{
    ConfigScript, RELOAD_SQL, SETTINGS_SQL, Setting, SettingsFilter, config_script, counts,
    parse_settings,
};

#[derive(Default)]
pub(super) struct ConfigLoad {
    pub settings: Vec<Setting>,
    pub error: Option<String>,
    pub loaded: bool,
}

pub(super) struct ConfigState {
    pub search: Entity<InputState>,
    pub needle: String,
    pub filter: SettingsFilter,
    pub data: ConfigLoad,
    pub in_flight: bool,
    /// The setting whose details are open.
    pub expanded: Option<String>,
}

impl ConfigState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<NexqlDesktopApp>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search name, category or description")
        });
        cx.subscribe(&search, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.ws.dba.config.needle = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        Self {
            search,
            needle: String::new(),
            filter: SettingsFilter::All,
            data: ConfigLoad::default(),
            in_flight: false,
            expanded: None,
        }
    }

    pub(super) fn forget_server(&mut self) {
        self.data = ConfigLoad::default();
        self.expanded = None;
    }

    /// The settings the view shows, in category order.
    pub(super) fn shown(&self) -> Vec<&Setting> {
        self.data
            .settings
            .iter()
            .filter(|s| self.filter.keeps(s) && s.matches(&self.needle))
            .collect()
    }
}

impl NexqlDesktopApp {
    pub(super) fn refresh_settings(&mut self) {
        if self.ws.dba.config.in_flight {
            return;
        }
        self.ws.dba.config.in_flight = true;
        self.read_on_meta(SETTINGS_SQL, DbaReply::Settings);
    }

    pub(super) fn on_settings(&mut self, result: Result<Vec<Vec<Option<String>>>, String>) {
        let c = &mut self.ws.dba.config;
        c.in_flight = false;
        c.data.loaded = true;
        match result {
            Ok(rows) => {
                c.data.settings = parse_settings(&rows);
                c.data.error = None;
            }
            Err(e) => c.data.error = Some(e),
        }
    }

    /// Runs `pg_reload_conf()` and reads the settings again.
    pub(super) fn reload_config(&mut self, cx: &mut Context<Self>) {
        if self.ws.access_mode == AccessMode::Read {
            self.ws
                .dba
                .log("Switch from READ to WRITE to reload the configuration.".into());
            self.offer_mode(
                AccessMode::Write,
                "Reloading the configuration needs WRITE mode.",
                None,
                cx,
            );
            return;
        }
        let Some(meta) = self.live().map(|l| Arc::clone(&l.meta)) else {
            return;
        };
        let mode = self.ws.access_mode;
        let (events, workspace) = (self.events.clone(), self.ws.id);
        self.env.runtime.spawn(async move {
            let sql = RELOAD_SQL.to_string();
            let result = execute(&meta, &sql, mode).await;
            let _ = events.send(UiEvent::Dba {
                workspace,
                reply: DbaReply::Signal { sql, result },
            });
        });
        cx.notify();
    }

    /// Opens script `which` for the setting called `name`.
    pub(super) fn open_config_script(
        &mut self,
        name: &str,
        which: ConfigScript,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(setting) = self
            .ws
            .dba
            .config
            .data
            .settings
            .iter()
            .find(|s| s.name == name)
            .cloned()
        else {
            return;
        };
        match config_script(which, &setting, &self.database_name()) {
            Ok(sql) => {
                let verb = which.label().to_ascii_lowercase().replace(' ', "_");
                self.open_script_tab(format!("{name}_{verb}.sql"), sql, window, cx);
            }
            Err(e) => self.warn(e, cx),
        }
    }

    pub(super) fn render_config(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let c = &self.ws.dba.config;
        let (changed, pending) = counts(&c.data.settings);

        let mut filters = h_flex().gap_1();
        for (idx, (f, icon, label)) in [
            (SettingsFilter::All, LucideIcon::Settings, "All"),
            (SettingsFilter::Changed, LucideIcon::Pencil, "Changed"),
            (
                SettingsFilter::PendingRestart,
                LucideIcon::RefreshCw,
                "Pending restart",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let kind = if c.filter == f {
                Btn::Active
            } else {
                Btn::Ghost
            };
            filters = filters.child(
                self.icon_label_button(("config-filter", idx), icon, label, kind)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ws.dba.config.filter = f;
                        cx.notify();
                    })),
            );
        }

        let toolbar = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(div().w(zpx(320.)).child(Input::new(&c.search).aria_label("Search settings of the server").small()))
            .child(filters)
            .child(div().flex_1())
            .child(self.icon_chip(
                "config-changed",
                LucideIcon::Pencil,
                changed.to_string(),
                "Settings changed from the built-in default",
                self.c(p.accent),
            ))
            .child(self.icon_chip(
                "config-pending",
                LucideIcon::Power,
                pending.to_string(),
                "Changed in a config file; waiting for a server restart",
                if pending > 0 {
                    self.c(p.warn)
                } else {
                    self.c(p.fg_muted)
                },
            ))
            .child(
                self.icon_button(
                    "config-refresh",
                    LucideIcon::RefreshCw,
                    "Read the settings again",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_settings();
                    cx.notify();
                })),
            )
            .child(
                self.icon_label_button(
                    "config-reload",
                    LucideIcon::RotateCw,
                    "Reload config",
                    Btn::Ghost,
                )
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(
                        "SELECT pg_reload_conf(): applies postgresql.conf and ALTER SYSTEM changes that need no restart",
                    )
                    .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| this.reload_config(cx))),
            );

        let shown = c.shown();
        let body = if self.live().is_none() {
            self.muted("Connect to a server to see its configuration.")
                .into_any_element()
        } else if let Some(e) = &c.data.error {
            self.muted(format!("Could not read pg_settings: {e}"))
                .into_any_element()
        } else if !c.data.loaded {
            self.muted("Loading…").into_any_element()
        } else if shown.is_empty() {
            self.muted("No setting matches.").into_any_element()
        } else {
            self.settings_table(&shown, cx).into_any_element()
        };

        v_flex()
            .p_3()
            .gap_3()
            .child(toolbar)
            .child(self.muted(format!(
                "{} of {} settings. Right-click a setting for ALTER SYSTEM, per-database, per-role and session scripts.",
                shown.len(),
                c.data.settings.len()
            )))
            .child(body)
    }

    fn settings_table(&self, shown: &[&Setting], cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let fg_muted = self.c(p.fg_muted);
        let mono = cx.theme().mono_font_family.clone();
        let hover = self.hover_bg();
        let weak = cx.entity().downgrade();
        let cell = |w: Option<f32>| {
            let el = div().min_w_0().px_1().truncate();
            match w {
                Some(w) => el.w(zpx(w)).flex_shrink_0(),
                None => el.flex_1(),
            }
        };
        let widths = [Some(320.), Some(180.), Some(130.), Some(110.), None];
        let mut header = h_flex().pb_1().border_b_1().border_color(self.c(p.border));
        for (w, title) in widths
            .iter()
            .zip(["Name", "Value", "Source", "Applies", "Description"])
        {
            header = header.child(cell(*w).text_xs().text_color(fg_muted).child(title));
        }
        let mut table = v_flex().min_w(zpx(1020.)).child(header);
        let mut category = "";
        for (r, s) in shown.iter().enumerate() {
            if s.category != category {
                category = &s.category;
                table = table.child(
                    div()
                        .pt_2()
                        .pb_0p5()
                        .text_xs()
                        .text_color(self.c(p.accent))
                        .child(SharedString::from(s.category.clone())),
                );
            }
            let name = s.name.clone();
            let open = c_open(self, &s.name);
            let (applies, tone) = match s.context.as_str() {
                "internal" => ("read-only", p.fg_muted),
                "postmaster" => ("restart", p.warn),
                "sighup" => ("reload", p.ok),
                "superuser-backend" | "backend" => ("new sessions", p.ok),
                _ => ("session", p.accent),
            };
            let toggle = name.clone();
            let mut line = h_flex()
                .id(SharedString::from(format!("setting-{name}")))
                .control(Role::ListItem, format!("{name}, {}", s.value))
                .debug_selector(|| format!("setting-{}", toggle))
                .py_1()
                .items_center()
                .text_ui()
                .cursor_pointer()
                .border_l_2()
                .hover(move |st| st.bg(hover))
                .on_click(cx.listener({
                    let name = name.clone();
                    move |this, _, _, cx| {
                        let c = &mut this.ws.dba.config;
                        c.expanded = if c.expanded.as_deref() == Some(&name) {
                            None
                        } else {
                            Some(name.clone())
                        };
                        cx.notify();
                    }
                }));
            line = if s.pending_restart {
                line.bg(self.ca(p.warn, 0.08)).border_color(self.c(p.warn))
            } else if s.changed() {
                line.border_color(self.c(p.accent))
            } else if r % 2 == 1 {
                line.bg(self.ca(p.bg2, 0.5))
                    .border_color(gpui_kit::transparent_black())
            } else {
                line.border_color(gpui_kit::transparent_black())
            };
            line = line
                .child(
                    cell(widths[0])
                        .flex()
                        .items_center()
                        .gap_1()
                        .font_family(mono.clone())
                        .child(
                            Icon::new(if open {
                                LucideIcon::ChevronDown
                            } else {
                                LucideIcon::ChevronRight
                            })
                            .size(zpx(12.))
                            .text_color(fg_muted),
                        )
                        .child(name.clone()),
                )
                .child(
                    cell(widths[1])
                        .font_family(mono.clone())
                        .when(s.changed(), |el| el.text_color(self.c(p.accent)))
                        .child(s.display_value()),
                )
                .child(cell(widths[2]).text_color(fg_muted).child(s.source.clone()))
                .child(
                    cell(widths[3]).flex().child(
                        div()
                            .px_1p5()
                            .rounded(zpx(4.))
                            .text_xs()
                            .bg(self.ca(tone, 0.15))
                            .text_color(self.c(tone))
                            .child(if s.pending_restart {
                                "pending restart"
                            } else {
                                applies
                            }),
                    ),
                )
                .child(
                    cell(widths[4])
                        .text_color(fg_muted)
                        .child(s.description.clone()),
                );
            let line = line.context_menu(object_menu::setting_menu(weak.clone(), (*s).clone()));
            table = table.child(line);
            if open {
                table = table.child(self.setting_details(s, cx));
            }
        }
        div().id("config-table").overflow_x_scroll().child(table)
    }

    fn setting_details(&self, s: &Setting, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.palette;
        let fact = |label: &'static str, value: String| {
            h_flex()
                .gap_2()
                .child(
                    div()
                        .w(zpx(110.))
                        .text_color(self.c(p.fg_muted))
                        .child(label),
                )
                .child(div().min_w_0().child(value))
        };
        let mut facts = v_flex()
            .gap_0p5()
            .text_ui()
            .child(fact("Type", s.vartype.clone()))
            .child(fact("Applies", s.applies().to_string()))
            .child(fact("Default", s.boot_value.clone()))
            .child(fact("Reset value", s.reset_value.clone()));
        if let Some(range) = s.range() {
            facts = facts.child(fact("Allowed", range));
        }
        let mut actions = h_flex().gap_1().flex_wrap();
        for (idx, which) in ConfigScript::ALL.into_iter().enumerate() {
            if !which.applies_to(s) {
                continue;
            }
            let name = s.name.clone();
            let icon = match which {
                ConfigScript::AlterSystem => LucideIcon::Pencil,
                ConfigScript::ResetSystem => LucideIcon::Undo2,
                ConfigScript::SetDatabase => LucideIcon::Database,
                ConfigScript::SetRole => LucideIcon::UserRound,
                ConfigScript::SetSession => LucideIcon::Terminal,
            };
            actions = actions.child(
                self.icon_label_button(
                    SharedString::from(format!("setting-action-{idx}")),
                    icon,
                    which.label(),
                    Btn::Ghost,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_config_script(&name, which, window, cx)
                })),
            );
        }
        v_flex()
            .ml_5()
            .my_1()
            .p_2()
            .gap_2()
            .rounded(zpx(6.))
            .bg(self.c(p.bg1))
            .border_1()
            .border_color(self.c(p.border))
            .child(facts)
            .child(actions)
    }
}

fn c_open(app: &NexqlDesktopApp, name: &str) -> bool {
    app.ws.dba.config.expanded.as_deref() == Some(name)
}
