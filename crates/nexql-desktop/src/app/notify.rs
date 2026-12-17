//! A system notification when something long ends while NexQL is not focused.
//!
//! It names the connection, the outcome and the time taken. Nothing else goes
//! into it: never SQL, data or error text, which a lock screen would show.
//! Sending goes through GPUI, which does it off the UI thread, ignores a
//! system without notifications, and only records them in tests.

use std::time::{Duration, Instant};

use gpui_kit::{Context, SystemNotification, Window};
use uuid::Uuid;

use super::NexqlDesktopApp;
use super::query::Origin;

/// What ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Job {
    Query,
    Notebook,
    Maintenance,
    Backup,
    Restore,
}

impl Job {
    fn name(self) -> &'static str {
        match self {
            Self::Query => "Query",
            Self::Notebook => "Notebook run",
            Self::Maintenance => "Maintenance",
            Self::Backup => "Backup",
            Self::Restore => "Restore",
        }
    }
}

/// A job that ran outside the query session, reported when it ends.
#[derive(Debug, Clone)]
pub(super) struct Finished {
    pub job: Job,
    pub connection: String,
    pub ok: bool,
    pub took: Duration,
}

fn duration_text(took: Duration) -> String {
    let secs = took.as_secs();
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

fn notification(done: &Finished) -> SystemNotification {
    let outcome = if done.ok { "finished" } else { "failed" };
    SystemNotification {
        // Its own tag, so one run does not replace the notice of another.
        tag: format!("nexql-run-{}", Uuid::new_v4()).into(),
        title: format!("{} {outcome}", done.job.name()).into(),
        body: format!("{} · {}", done.connection, duration_text(done.took)).into(),
        actions: Vec::new(),
    }
}

impl NexqlDesktopApp {
    /// Raises a notification for `done` if it took long enough and no NexQL
    /// window has focus.
    pub(super) fn notify_finished(&self, done: &Finished, window: &Window, cx: &mut Context<Self>) {
        let settings = &self.env.settings;
        if !settings.notify_long_queries
            || done.took <= Duration::from_secs(settings.notify_after_secs.into())
            || window.is_window_active()
        {
            return;
        }
        let focused_elsewhere =
            super::windows::others(self.seq, cx)
                .into_iter()
                .any(|(handle, _)| {
                    handle
                        .update(cx, |_, window, _| window.is_window_active())
                        .unwrap_or(false)
                });
        if !focused_elsewhere {
            cx.show_system_notification(notification(done));
        }
    }

    /// Reports the statement that just ended in `self.ws`. A Run all is one
    /// run: it is reported when no further cell has started.
    pub(super) fn notify_run_ended(
        &mut self,
        origin: Origin,
        mut started: Instant,
        ok: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let job = match origin {
            Origin::Editor | Origin::Explain => Job::Query,
            Origin::Maintenance => Job::Maintenance,
            Origin::Notebook(_) => {
                if self.ws.notebook_run.is_some() {
                    if self.ws.running.is_some() {
                        return;
                    }
                    started = self.ws.notebook_run.take().unwrap_or(started);
                }
                Job::Notebook
            }
        };
        let done = Finished {
            job,
            connection: self.ws.profile.clone().unwrap_or_default(),
            ok,
            took: started.elapsed(),
        };
        self.notify_finished(&done, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_is_the_connection_the_outcome_and_the_time() {
        let done = |job, ok, secs| {
            let n = notification(&Finished {
                job,
                connection: "staging".into(),
                ok,
                took: Duration::from_secs(secs),
            });
            (n.title.to_string(), n.body.to_string())
        };
        assert_eq!(
            done(Job::Query, true, 12),
            ("Query finished".into(), "staging · 12 s".into())
        );
        assert_eq!(
            done(Job::Restore, false, 65),
            ("Restore failed".into(), "staging · 1 min 5 s".into())
        );
        assert_eq!(done(Job::Backup, true, 3_720).1, "staging · 1 h 2 min");
    }
}
