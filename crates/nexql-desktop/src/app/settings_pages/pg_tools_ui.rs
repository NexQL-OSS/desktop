//! "Download PostgreSQL client tools": the button and status shown wherever a
//! missing `psql` / `pg_dump` / `pg_restore` is reported (Settings, Backup,
//! the psql pane). The work is in [`crate::pg_tools_fetch`]; it runs on the
//! tokio runtime while a UI task polls its progress.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, div, prelude::FluentBuilder as _,
};
use nexql_state::PrivacyMode;

use super::super::NexqlDesktopApp;
use super::super::ui::Btn;
use crate::pg_tools_fetch;

/// Progress of a client-tools download.
#[derive(Debug, Clone, Default)]
pub(in crate::app) enum ToolsFetch {
    #[default]
    Idle,
    Running {
        label: String,
        received: u64,
        total: Option<u64>,
    },
    Done(String),
    Failed(String),
}

/// A tool a view needed and could not use, so the view can offer the download.
#[derive(Debug, Clone)]
pub(in crate::app) struct MissingTool {
    pub tool: String,
    /// The connected server's major, when known: the download matches it.
    pub server_major: Option<u32>,
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

impl NexqlDesktopApp {
    /// Why downloads are off, if they are.
    pub(in crate::app) fn pg_tools_download_blocked(&self) -> Option<&'static str> {
        if self.env.settings.privacy == PrivacyMode::HipaaStrict {
            return Some(
                "HIPAA-strict privacy is on, so NexQL does not download anything. Install the \
                 PostgreSQL client tools yourself and set their folder under PostgreSQL client tools \
                 in Settings.",
            );
        }
        // Until release checksums are pinned, a download could never be verified.
        let pinned = crate::pg_tools_fetch::manifest().is_ok_and(|m| {
            m.iter()
                .any(|a| crate::pg_tools_fetch::checksum_is_usable(&a.sha256).is_ok())
        });
        (!pinned).then_some(
            "This build has no verified PostgreSQL client tools to download yet. Install them \
             yourself and set their folder under PostgreSQL client tools in Settings.",
        )
    }

    /// The connected server's major version, when the dashboard has read it.
    pub(in crate::app) fn connected_server_major(&self) -> Option<u32> {
        self.ws
            .dba
            .dash
            .kpis
            .as_ref()
            .and_then(|k| crate::pg_tools::server_major(&k.version))
    }

    /// Remembers that `tool` was missing or too old, to offer the download.
    pub(in crate::app) fn note_missing_pg_tool(&mut self, tool: &str, server_major: Option<u32>) {
        self.settings_form.tools_missing = Some(MissingTool {
            tool: tool.to_string(),
            server_major,
        });
    }

    pub(in crate::app) fn start_pg_tools_download(
        &mut self,
        server_major: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.settings_form.tools_fetch, ToolsFetch::Running { .. }) {
            return;
        }
        if let Some(why) = self.pg_tools_download_blocked() {
            self.settings_form.tools_fetch = ToolsFetch::Failed(why.into());
            cx.notify();
            return;
        }
        let picked = pg_tools_fetch::manifest().and_then(|entries| {
            let target = pg_tools_fetch::current_target().ok_or_else(|| {
                format!(
                    "NexQL has no PostgreSQL client tools to download for {} {}.",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                )
            })?;
            let archive = pg_tools_fetch::select_archive(&entries, target, server_major)?;
            pg_tools_fetch::checksum_is_usable(&archive.sha256)?;
            Ok(archive)
        });
        let archive = match picked {
            Ok(archive) => archive,
            Err(why) => {
                self.settings_form.tools_fetch = ToolsFetch::Failed(why);
                cx.notify();
                return;
            }
        };
        self.settings_form.tools_fetch = ToolsFetch::Running {
            label: format!("PostgreSQL {} client tools", archive.version),
            received: 0,
            total: None,
        };
        let progress = Arc::new(Mutex::new((0u64, None::<u64>)));
        let sink = Arc::clone(&progress);
        let data_dir = self.env.data_dir.clone();
        let job = self.env.runtime.spawn(async move {
            pg_tools_fetch::download_and_install(archive, data_dir, move |received, total| {
                if let Ok(mut p) = sink.lock() {
                    *p = (received, total);
                }
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            while !job.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let (received, total) = progress.lock().map(|p| *p).unwrap_or_default();
                let alive = this.update(cx, |app, cx| {
                    if let ToolsFetch::Running {
                        received: r,
                        total: t,
                        ..
                    } = &mut app.settings_form.tools_fetch
                    {
                        *r = received;
                        *t = total;
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |app, cx| app.finish_pg_tools_download(result, cx));
        })
        .detach();
        cx.notify();
    }

    fn finish_pg_tools_download(
        &mut self,
        result: Result<std::path::PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        let label = match &self.settings_form.tools_fetch {
            ToolsFetch::Running { label, .. } => label.clone(),
            _ => "PostgreSQL client tools".into(),
        };
        self.settings_form.tools_fetch = match result {
            Ok(bin) => {
                self.settings_form.tools_missing = None;
                let note = format!("{label} installed in {}.", bin.display());
                self.log(note.clone());
                ToolsFetch::Done(note)
            }
            Err(why) => {
                self.log(format!("Downloading {label} failed: {why}"));
                ToolsFetch::Failed(why)
            }
        };
        self.check_pg_tools(cx);
    }

    /// The download button with its status line.
    pub(in crate::app) fn render_pg_tools_download(
        &self,
        id: &'static str,
        server_major: Option<u32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fetch = &self.settings_form.tools_fetch;
        let blocked = self.pg_tools_download_blocked();
        let running = matches!(fetch, ToolsFetch::Running { .. });
        let kind = if blocked.is_some() || running {
            Btn::Disabled
        } else {
            Btn::Primary
        };
        let mut button = self.kit().action(
            id,
            Some(if running {
                LucideIcon::LoaderCircle
            } else {
                LucideIcon::Download
            }),
            if running {
                "Downloading..."
            } else {
                "Download PostgreSQL client tools"
            },
            kind,
        );
        if kind != Btn::Disabled {
            button =
                button.on_click(cx.listener(move |this, _, _, cx| {
                    this.start_pg_tools_download(server_major, cx)
                }));
        }
        let status = match fetch {
            ToolsFetch::Idle => None,
            ToolsFetch::Running {
                label,
                received,
                total,
            } => Some((
                match total {
                    Some(t) => format!("{label}: {} of {}", megabytes(*received), megabytes(*t)),
                    None => format!("{label}: {}", megabytes(*received)),
                },
                self.palette.fg1,
            )),
            ToolsFetch::Done(note) => Some((note.clone(), self.palette.ok)),
            ToolsFetch::Failed(why) => Some((why.clone(), self.palette.err)),
        };
        v_flex()
            .gap_1p5()
            .child(h_flex().gap_2().items_center().child(button))
            .when_some(status, |el, (text, color)| {
                el.child(div().text_color(self.c(color)).child(text))
            })
            .when_some(blocked, |el, why| el.child(self.muted(why)))
            .into_any_element()
    }

    /// A notice with the download, when one of `tools` was found missing or
    /// too old, or a download is under way.
    pub(in crate::app) fn render_missing_pg_tool(
        &self,
        id: &'static str,
        tools: &[&str],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let missing = self
            .settings_form
            .tools_missing
            .as_ref()
            .filter(|m| tools.contains(&m.tool.as_str()));
        let running = matches!(
            self.settings_form.tools_fetch,
            ToolsFetch::Running { .. } | ToolsFetch::Failed(_)
        );
        if missing.is_none() && !running {
            return None;
        }
        let server_major = missing
            .and_then(|m| m.server_major)
            .or_else(|| self.connected_server_major());
        let headline = match missing {
            Some(m) => format!(
                "{} is not available{}. NexQL can download the PostgreSQL client tools for you.",
                m.tool,
                m.server_major
                    .map(|v| format!(" in version {v} or newer"))
                    .unwrap_or_default()
            ),
            None => "PostgreSQL client tools".to_string(),
        };
        Some(
            v_flex()
                .gap_2()
                .p_3()
                .border_1()
                .rounded_md()
                .border_color(self.ca(self.palette.warn, 0.5))
                .child(self.muted(headline))
                .child(self.render_pg_tools_download(id, server_major, cx))
                .into_any_element(),
        )
    }
}
