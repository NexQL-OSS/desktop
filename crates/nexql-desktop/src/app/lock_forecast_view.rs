//! Shows which locks a schema change takes before it runs: the mode, a
//! rewrite, the table's size and the sessions that hold a conflicting lock.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, hsla, prelude::FluentBuilder as _,
};
use nexql_desktop_engine::{PARSER_MAJOR, PinnedSession, quote_literal};
use nexql_planner::{LockForecast, LockMode, RelationKind, Rewrite, Scan, Target, forecast};
use nexql_policy::AccessMode;
use uuid::Uuid;

use super::query::{Origin, PendingRun};
use super::ui::{Btn, CARD_RADIUS, TextScale as _};
use super::{NexqlDesktopApp, UiEvent};
use crate::access::FollowsFocus as _;
use crate::connection_marks::{self, Mark};
use crate::kit::zpx;
use crate::result_analysis::fmt_number;

/// More entries than this are summed up in the question.
const ENTRIES_LISTED: usize = 6;
const NOTHING: &str =
    "Nothing to forecast: this only creates new objects or reads and changes rows.";
/// Longest wait for the server before the question says it could not read.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// A session that holds a lock the statement would wait for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Blocker {
    /// `None` for a prepared transaction.
    pub pid: Option<i32>,
    pub user: Option<String>,
    pub state: Option<String>,
    pub seconds: Option<i64>,
    pub query: Option<String>,
}

/// What the server says about one entry of a forecast.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Facts {
    pub found: bool,
    /// Written without a schema and not on the default search path.
    pub guessed: bool,
    pub rows: Option<i64>,
    /// `pg_size_pretty` of the table with its indexes.
    pub size: Option<String>,
    /// Someone holds ACCESS EXCLUSIVE, so the size cannot be read.
    pub locked: bool,
    pub blockers: Vec<Blocker>,
}

pub(super) struct LockPrompt {
    pub id: Uuid,
    /// `None` when the person only asked to look.
    run: Option<PendingRun>,
    pub entries: Vec<LockForecast>,
    /// One per entry once read, else empty.
    pub facts: Vec<Facts>,
    pub problem: Option<String>,
    /// The lookup ended.
    pub ready: bool,
}

impl LockPrompt {
    /// A run is not interrupted by a dialog until there is something to ask.
    pub(super) fn is_shown(&self) -> bool {
        self.ready || self.run.is_none()
    }

    fn title(&self) -> &'static str {
        if self.run.is_some() {
            "Check the locks before running"
        } else {
            "Lock forecast"
        }
    }
}

/// Whether the person has to see `entry` before it runs.
fn worth_asking(entry: &LockForecast, server_major: u32) -> bool {
    match entry.target {
        Target::NotATable => false,
        // The server refuses a typo itself; newer syntax it may well run.
        Target::Unparsed => server_major > PARSER_MAJOR,
        _ => entry.is_risky(),
    }
}

/// Whether the entry is about something that already exists.
fn is_there(entry: &LockForecast, facts: Option<&Facts>) -> bool {
    match entry.target {
        Target::Relation { .. } | Target::Schema(_) => facts.is_none_or(|f| f.found),
        _ => true,
    }
}

/// `(ix, relkinds, schema, name)` for the entries that name something.
fn wanted(entries: &[LockForecast]) -> Vec<String> {
    let text = |value: Option<&str>| match value {
        Some(value) => quote_literal(value),
        None => "NULL".into(),
    };
    entries
        .iter()
        .enumerate()
        .filter_map(|(ix, entry)| {
            let kinds = match &entry.target {
                // `ALTER TABLE` also renames views.
                Target::Relation {
                    kind: RelationKind::Table,
                    ..
                }
                | Target::Schema(_) => "rpfvm",
                Target::Relation {
                    kind: RelationKind::Index,
                    ..
                } => "iI",
                Target::Relation {
                    kind: RelationKind::View,
                    ..
                } => "v",
                Target::Relation {
                    kind: RelationKind::MaterializedView,
                    ..
                } => "m",
                _ => return None,
            };
            Some(format!(
                "({ix}, '{kinds}', {}::pg_catalog.text, {}::pg_catalog.text)",
                text(entry.schema()),
                text(entry.relation()),
            ))
        })
        .collect()
}

/// Reads what exists, its size and estimate. Takes no lock that could wait:
/// partitions come from `pg_inherits`, and the size of a table that someone
/// holds ACCESS EXCLUSIVE on is left out.
fn facts_sql(wanted: &[String]) -> String {
    format!(
        "WITH RECURSIVE want(ix, kinds, schema, name) AS (VALUES {}), \
         hit AS (\
           SELECT w.ix, c.oid, \
                  w.schema IS NULL AND NOT pg_catalog.pg_table_is_visible(c.oid) AS guessed \
           FROM want w \
           JOIN pg_catalog.pg_class c ON pg_catalog.strpos(w.kinds, c.relkind::text) > 0 \
                AND (w.name IS NULL OR c.relname = w.name) \
           JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                AND CASE WHEN w.schema IS NULL \
                         THEN n.nspname NOT IN ('pg_catalog', 'information_schema') \
                         ELSE n.nspname = w.schema END), \
         chosen AS (\
           SELECT * FROM hit h WHERE NOT h.guessed OR NOT EXISTS (\
             SELECT 1 FROM hit v WHERE v.ix = h.ix AND NOT v.guessed)), \
         tree(ix, oid) AS (\
           SELECT c.ix, coalesce(i.indrelid, c.oid) FROM chosen c \
           LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid \
           UNION \
           SELECT t.ix, h.inhrelid FROM tree t \
           JOIN pg_catalog.pg_inherits h ON h.inhparent = t.oid), \
         locks AS (\
           SELECT relation FROM pg_catalog.pg_locks \
           WHERE locktype = 'relation' AND mode = 'AccessExclusiveLock' \
             AND database = (SELECT oid FROM pg_catalog.pg_database \
                             WHERE datname = pg_catalog.current_database())), \
         taken AS (\
           SELECT DISTINCT t.ix FROM (SELECT * FROM tree UNION SELECT ix, oid FROM chosen) t \
           JOIN locks l ON l.relation = t.oid) \
         SELECT w.ix, \
           EXISTS (SELECT 1 FROM chosen c WHERE c.ix = w.ix), \
           EXISTS (SELECT 1 FROM chosen c WHERE c.ix = w.ix AND c.guessed), \
           (SELECT CASE WHEN min(c.reltuples) < 0 THEN NULL \
                        ELSE sum(c.reltuples)::pg_catalog.int8 END \
            FROM tree t JOIN pg_catalog.pg_class c ON c.oid = t.oid AND c.relkind <> 'p' \
            WHERE t.ix = w.ix), \
           CASE WHEN w.ix IN (SELECT ix FROM taken) THEN NULL ELSE (\
             SELECT pg_catalog.pg_size_pretty(sum(pg_catalog.pg_total_relation_size(\
                    CASE WHEN w.ix IN (SELECT ix FROM taken) THEN NULL ELSE t.oid END))) \
             FROM tree t WHERE t.ix = w.ix) END, \
           w.ix IN (SELECT ix FROM taken), \
           (SELECT pg_catalog.string_agg(t.oid::text, ',') \
            FROM (SELECT * FROM tree UNION SELECT ix, oid FROM chosen) t WHERE t.ix = w.ix) \
         FROM want w ORDER BY w.ix",
        wanted.join(", ")
    )
}

/// The modes another session may not hold for `lock` to be granted. Without a
/// forecast any lock may be in the way.
fn in_the_way(lock: Option<LockMode>) -> Vec<&'static str> {
    let lock = lock.unwrap_or(LockMode::AccessExclusive);
    LockMode::ALL
        .into_iter()
        .filter(|held| lock.conflicts_with(*held))
        .map(LockMode::pg_name)
        .collect()
}

/// `tables` are `(ix, comma-separated oids, lock)`. `own` is the session that
/// would run the statement.
fn blockers_sql(tables: &[(usize, String, Option<LockMode>)], own: Option<i32>) -> String {
    let rows: Vec<String> = tables
        .iter()
        .map(|(ix, oids, lock)| {
            let modes: Vec<String> = in_the_way(*lock).into_iter().map(quote_literal).collect();
            format!(
                "({ix}, '{{{oids}}}'::pg_catalog.oid[], ARRAY[{}])",
                modes.join(", ")
            )
        })
        .collect();
    let own = own.map_or("NULL".to_string(), |pid| pid.to_string());
    format!(
        "WITH want(ix, oids, modes) AS (VALUES {}) \
         SELECT w.ix, l.pid, a.usename, a.state, \
           extract(epoch FROM pg_catalog.now() - coalesce(a.xact_start, a.query_start))::\
           pg_catalog.int8 AS age, \
           pg_catalog.left(pg_catalog.regexp_replace(a.query, '\\s+', ' ', 'g'), 80) \
         FROM want w \
         CROSS JOIN LATERAL (\
           SELECT DISTINCT k.pid FROM pg_catalog.pg_locks k \
           WHERE k.locktype = 'relation' AND k.granted \
             AND k.database = (SELECT oid FROM pg_catalog.pg_database \
                               WHERE datname = pg_catalog.current_database()) \
             AND k.relation = ANY (w.oids) AND k.mode = ANY (w.modes) \
             AND k.pid IS DISTINCT FROM pg_catalog.pg_backend_pid() \
             AND k.pid IS DISTINCT FROM {own}) l \
         LEFT JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid \
         ORDER BY w.ix, age DESC NULLS LAST LIMIT 50",
        rows.join(", ")
    )
}

async fn read_facts(
    meta: &PinnedSession,
    session: Option<&PinnedSession>,
    entries: &[LockForecast],
) -> Result<Vec<Facts>, String> {
    let mut facts = vec![Facts::default(); entries.len()];
    let wanted = wanted(entries);
    if wanted.is_empty() {
        return Ok(facts);
    }
    let rows = meta
        .query_rows(&facts_sql(&wanted))
        .await
        .map_err(|e| e.to_string())?;
    let mut tables = Vec::new();
    for row in rows {
        let cell = |i: usize| row.get(i).and_then(Option::as_deref);
        let Some(ix) = cell(0).and_then(|v| v.parse::<usize>().ok()) else {
            continue;
        };
        let (Some(slot), Some(entry)) = (facts.get_mut(ix), entries.get(ix)) else {
            continue;
        };
        slot.found = cell(1) == Some("t");
        slot.guessed = cell(2) == Some("t");
        slot.rows = cell(3).and_then(|v| v.parse().ok());
        slot.size = cell(4).map(str::to_string);
        slot.locked = cell(5) == Some("t");
        if let Some(oids) = cell(6) {
            tables.push((ix, oids.to_string(), entry.lock));
        }
    }
    if tables.is_empty() {
        return Ok(facts);
    }
    // In a transaction the person's own session holds locks that are no
    // obstacle to it.
    let own = match session.filter(|s| s.in_transaction()) {
        Some(session) => session.backend_pid().await.ok(),
        None => None,
    };
    let rows = meta
        .query_rows(&blockers_sql(&tables, own))
        .await
        .map_err(|e| e.to_string())?;
    for row in rows {
        let cell = |i: usize| row.get(i).and_then(Option::as_deref);
        let slot = cell(0)
            .and_then(|v| v.parse::<usize>().ok())
            .and_then(|ix| facts.get_mut(ix));
        if let Some(slot) = slot {
            slot.blockers.push(Blocker {
                pid: cell(1).and_then(|v| v.parse().ok()),
                user: cell(2).map(str::to_string),
                state: cell(3).map(str::to_string),
                seconds: cell(4).and_then(|v| v.parse().ok()),
                query: cell(5).map(str::to_string),
            });
        }
    }
    Ok(facts)
}

fn age(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < 120 => format!("{s} s"),
        s if s < 7200 => format!("{} min", s / 60),
        s => format!("{} h", s / 3600),
    }
}

fn blocker_line(blocker: &Blocker) -> String {
    let mut text = match blocker.pid {
        Some(pid) => format!("pid {pid}"),
        None => "a prepared transaction".to_string(),
    };
    for part in [
        blocker.user.clone(),
        blocker.state.clone(),
        blocker.seconds.map(age),
    ]
    .into_iter()
    .flatten()
    {
        text.push_str(&format!(", {part}"));
    }
    if let Some(query) = blocker.query.as_deref().filter(|q| !q.is_empty()) {
        text.push_str(&format!(": {query}"));
    }
    text
}

fn not_read(why: &str) -> String {
    format!("Could not read the size and sessions: {why}")
}

fn heading(entry: &LockForecast) -> String {
    match entry.target_name() {
        Some(target) => format!("{} on {target}", entry.statement),
        None => entry.statement.clone(),
    }
}

fn lock_line(entry: &LockForecast) -> String {
    match (&entry.outcome, entry.lock) {
        (_, Some(lock)) => format!("{} lock. {}", lock.name(), lock.waits()),
        (nexql_planner::Outcome::NotKnown(why), None) => format!("Lock not known. {why}"),
        (nexql_planner::Outcome::Known, None) => "Lock not known.".into(),
    }
}

fn data_line(entry: &LockForecast) -> Option<String> {
    let rewrite = match &entry.rewrite {
        Rewrite::No => "No rewrite.".to_string(),
        Rewrite::Yes(why) => format!("Rewrites the table: {why}."),
        Rewrite::Depends(why) => format!("May rewrite the table: {why}."),
        Rewrite::NotKnown => return None,
    };
    let scan = match &entry.scan {
        Scan::No => String::new(),
        Scan::Yes => " Reads the whole table under the lock.".into(),
        Scan::Depends(why) => format!(" May read the table: {why}."),
        Scan::NotKnown => String::new(),
    };
    Some(rewrite + &scan)
}

fn size_line(facts: &Facts) -> Option<String> {
    if !facts.found {
        return Some("Not found on this connection.".into());
    }
    let rows = facts.rows.map(|rows| match rows {
        1 => "about 1 row".to_string(),
        rows => format!("about {} rows", fmt_number(rows as f64)),
    });
    let size = match (&facts.size, facts.locked) {
        (Some(size), _) => format!("Size {size}"),
        (None, true) => "Size not read, the table is locked".into(),
        (None, false) => "Size not read".into(),
    };
    Some(match rows {
        Some(rows) => format!("{size}, {rows}."),
        None => format!("{size}."),
    })
}

impl NexqlDesktopApp {
    fn server_major(&self) -> Option<u32> {
        self.live().and_then(|l| l.session.server_major())
    }

    /// The entries of `sql` that need a look before it runs. None when the
    /// person said not to ask on this connection; production always asks.
    pub(super) fn locks_to_check(
        &self,
        sql: &str,
        mode: AccessMode,
        origin: Origin,
        whole_table_seen: bool,
    ) -> Vec<LockForecast> {
        if mode == AccessMode::Read || origin == Origin::Explain {
            return Vec::new();
        }
        let quiet = !self.on_production()
            && self.ws.profile.as_ref().is_some_and(|name| {
                connection_marks::has(&self.env.state_store, Mark::LockForecastQuiet, name)
            });
        let Some(major) = self.server_major().filter(|_| !quiet) else {
            return Vec::new();
        };
        let mut entries = forecast(sql, major);
        entries.retain(|e| {
            // Agreed to already, as emptying the table.
            worth_asking(e, major) && !(whole_table_seen && e.statement == "TRUNCATE")
        });
        entries
    }

    /// The Lock forecast command, on the selection or the statement at the
    /// cursor. Nothing is run.
    pub(super) fn forecast_active_sql(&mut self, cx: &mut Context<Self>) {
        if !self.tab_matches(cx) {
            return;
        }
        let Some((_, text, range)) = self.active_sql_span(false, cx) else {
            self.warn("There is no statement to look at.", cx);
            return;
        };
        let Some(major) = self.server_major() else {
            self.warn("Not connected. Connect for a lock forecast.", cx);
            return;
        };
        if self.ws.whole_table.is_some()
            || self.ws.dry_run.is_some()
            || self.ws.lock_forecast.is_some()
        {
            return;
        }
        let entries = forecast(text.get(range).unwrap_or_default(), major);
        self.check_locks(None, entries, cx);
    }

    /// Looks up what `entries` would lock. A run with nothing to ask about
    /// starts when the answer is in.
    pub(super) fn check_locks(
        &mut self,
        run: Option<PendingRun>,
        entries: Vec<LockForecast>,
        cx: &mut Context<Self>,
    ) {
        let id = Uuid::new_v4();
        self.ws.lock_forecast = Some(LockPrompt {
            id,
            run,
            entries: entries.clone(),
            facts: Vec::new(),
            problem: None,
            ready: false,
        });
        let Some((meta, session)) = self
            .live()
            .map(|l| (Arc::clone(&l.meta), Arc::clone(&l.session)))
        else {
            self.on_lock_facts(id, Err("there is no connection".into()), cx);
            return;
        };
        let events = self.events.clone();
        let workspace = self.ws.id;
        self.env.runtime.spawn(async move {
            let read = read_facts(&meta, Some(&session), &entries);
            let result = tokio::time::timeout(LOOKUP_TIMEOUT, read)
                .await
                .unwrap_or_else(|_| Err("the server took too long to answer".into()));
            let _ = events.send(UiEvent::LockFacts {
                workspace,
                id,
                result,
            });
        });
        cx.notify();
    }

    pub(super) fn on_lock_facts(
        &mut self,
        id: Uuid,
        result: Result<Vec<Facts>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.ws.lock_forecast.as_mut().filter(|p| p.id == id) else {
            return;
        };
        prompt.ready = true;
        match result {
            Ok(facts) => prompt.facts = facts,
            Err(why) => prompt.problem = Some(why),
        }
        // Only what exists can be in anyone's way.
        if prompt.run.is_some() && !prompt.facts.is_empty() {
            let (entries, facts) = std::mem::take(&mut prompt.entries)
                .into_iter()
                .zip(std::mem::take(&mut prompt.facts))
                .filter(|(entry, facts)| is_there(entry, Some(facts)))
                .unzip();
            prompt.entries = entries;
            prompt.facts = facts;
            if prompt.entries.is_empty() {
                self.run_after_locks(cx);
                return;
            }
        }
        cx.notify();
    }

    fn run_after_locks(&mut self, cx: &mut Context<Self>) {
        let Some(run) = self.ws.lock_forecast.take().and_then(|p| p.run) else {
            return;
        };
        self.resume_run(
            PendingRun {
                locks_seen: true,
                ..run
            },
            cx,
        );
    }

    /// The question and what it is about, for a screen reader.
    pub(super) fn lock_text(&self) -> (String, String) {
        let Some(prompt) = self.ws.lock_forecast.as_ref() else {
            return Default::default();
        };
        let mut about: Vec<String> = Vec::new();
        for (ix, entry) in prompt.entries.iter().take(ENTRIES_LISTED).enumerate() {
            about.push(format!("{}.", heading(entry)));
            about.push(lock_line(entry));
            about.extend(data_line(entry));
            let blockers = prompt.facts.get(ix).map_or(&[][..], |f| &f.blockers);
            if !blockers.is_empty() {
                let lines: Vec<String> = blockers.iter().map(blocker_line).collect();
                about.push(format!("It would wait for: {}.", lines.join("; ")));
            }
        }
        if prompt.entries.is_empty() {
            about.push(NOTHING.into());
        }
        about.extend(prompt.problem.as_ref().map(|why| not_read(why)));
        (prompt.title().into(), about.join(" "))
    }

    pub(super) fn cancel_lock_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.ws.lock_forecast.take() else {
            return;
        };
        if let Some(run) = prompt.run {
            self.drop_held_run(run.origin);
            self.warn("Not run.", cx);
        }
        cx.notify();
    }

    pub(super) fn confirm_locks(&mut self, quiet: bool, cx: &mut Context<Self>) {
        if quiet
            && !self.on_production()
            && let Some(name) = self.ws.profile.clone()
            && let Err(why) =
                connection_marks::set(&self.env.state_store, Mark::LockForecastQuiet, &name)
        {
            self.log(format!("Could not save \"don't ask again\": {why}"));
        }
        self.run_after_locks(cx);
    }

    /// The one-line forecasts for the SQL preview of a guided dialog.
    pub(super) fn lock_summaries(&self, sql: &str) -> Vec<Div> {
        let Some(major) = self.server_major() else {
            return Vec::new();
        };
        forecast(sql, major)
            .iter()
            .filter(|e| !matches!(e.target, Target::NotATable | Target::Unparsed))
            .map(|entry| {
                let color = if entry.is_risky() {
                    self.palette.warn
                } else {
                    self.palette.fg_muted
                };
                div()
                    .text_small()
                    .text_color(self.c(color))
                    .debug_selector(|| "ddl-lock-summary".into())
                    .child(entry.summary())
            })
            .collect()
    }

    fn lock_entry(&self, entry: &LockForecast, facts: Option<&Facts>, ready: bool) -> Div {
        let strong = !entry.is_known() || entry.lock.is_some_and(|l| l >= LockMode::Share);
        let lock = div()
            .when(strong, |el| el.text_color(self.c(self.palette.warn)))
            .child(lock_line(entry));
        let named = matches!(entry.target, Target::Relation { .. } | Target::Schema(_));
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading(entry)),
            )
            .child(lock)
            .children(data_line(entry).map(|line| div().child(line)))
            .children(entry.note.clone().map(|note| self.muted(note)))
            .when_some(facts.filter(|_| named), |el, facts| {
                let el = el
                    .children(size_line(facts).map(|line| self.muted(line)))
                    .when(facts.guessed, |el| {
                        el.child(self.muted(
                            "The name is not on the default search path. \
                             Every table with this name was looked at.",
                        ))
                    });
                if !facts.found {
                    el
                } else if facts.blockers.is_empty() {
                    el.child(self.muted("No session holds a conflicting lock now."))
                } else {
                    el.child(
                        div()
                            .text_color(self.c(self.palette.warn))
                            .debug_selector(|| "lock-blockers".into())
                            .child("It would wait for:"),
                    )
                    .children(
                        facts
                            .blockers
                            .iter()
                            .map(|b| div().text_small().child(blocker_line(b))),
                    )
                }
            })
            .when(!ready, |el| el.child(self.muted("Reading the table…")))
    }

    pub(super) fn render_lock_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(prompt) = self.ws.lock_forecast.as_ref() else {
            return div().into_any_element();
        };
        let asks = prompt.run.is_some();
        let production = self.on_production();
        let more = prompt.entries.len().saturating_sub(ENTRIES_LISTED);
        let cancel = self
            .button(
                "lock-cancel",
                if asks { "Cancel" } else { "Close" },
                Btn::Primary,
            )
            .debug_selector(|| "lock-cancel".into())
            .on_click(cx.listener(|this, _, _, cx| this.cancel_lock_prompt(cx)));
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.5))
            .child(
                div()
                    .w(zpx(560.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded(zpx(CARD_RADIUS))
                    .bg(self.c(self.palette.bg0))
                    .border_1()
                    .border_color(self.c(self.palette.border))
                    .shadow_lg()
                    .debug_selector(|| "lock-prompt".into())
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(prompt.title()),
                    )
                    .child(
                        div()
                            .id("lock-entries")
                            .max_h(zpx(380.))
                            .scrolls("lock-entries")
                            .flex()
                            .flex_col()
                            .gap_3()
                            .children(prompt.entries.iter().take(ENTRIES_LISTED).enumerate().map(
                                |(ix, entry)| {
                                    self.lock_entry(entry, prompt.facts.get(ix), prompt.ready)
                                },
                            ))
                            .when(more > 0, |el| {
                                el.child(self.muted(format!("And {more} more.")))
                            })
                            .when(prompt.entries.is_empty(), |el| el.child(NOTHING)),
                    )
                    .children(prompt.problem.as_ref().map(|why| {
                        div()
                            .text_color(self.c(self.palette.warn))
                            .child(not_read(why))
                    }))
                    .child(self.muted("Locks are held until the transaction ends."))
                    .child(self.muted(format!(
                        "Connection: {}{}",
                        self.target_name(&self.ws.key()),
                        if production { " (production)" } else { "" }
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap_2()
                            .pt_2()
                            .when(asks && !production && self.ws.profile.is_some(), |el| {
                                el.child(
                                    self.button(
                                        "lock-quiet",
                                        "Run, don't ask again here",
                                        Btn::Ghost,
                                    )
                                    .debug_selector(|| "lock-quiet".into())
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.confirm_locks(true, cx)),
                                    ),
                                )
                            })
                            .when(asks, |el| {
                                el.child(
                                    self.button("lock-run", "Run", Btn::Normal)
                                        .debug_selector(|| "lock-run".into())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_locks(false, cx);
                                        })),
                                )
                            })
                            .child(cancel),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_risky_changes_are_asked_about() {
        let asked = |sql: &str, major| forecast(sql, major).iter().any(|e| worth_asking(e, major));
        for sql in [
            "ALTER TABLE t ADD COLUMN x int",
            "CREATE INDEX ON t (a)",
            "DO $$ BEGIN END $$",
            "DROP TABLE t",
            "VACUUM FULL",
        ] {
            assert!(asked(sql, 17), "{sql}");
        }
        for sql in [
            "CREATE TABLE fresh (id int)",
            "CREATE INDEX CONCURRENTLY ON t (a)",
            "ANALYZE t",
            "COMMENT ON TABLE t IS 'x'",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
            "GRANT SELECT ON t TO u",
            "UPDATE t SET a = 1",
            "ALTER TABLE t FROBNICATE",
        ] {
            assert!(!asked(sql, 17), "{sql}");
        }
        assert!(asked("ALTER TABLE t FROBNICATE", PARSER_MAJOR + 1));
    }

    #[test]
    fn blockers_are_those_that_conflict() {
        assert_eq!(
            in_the_way(Some(LockMode::Share)),
            [
                "RowExclusiveLock",
                "ShareUpdateExclusiveLock",
                "ShareRowExclusiveLock",
                "ExclusiveLock",
                "AccessExclusiveLock"
            ]
        );
        assert_eq!(in_the_way(None).len(), 8);
    }

    #[test]
    fn a_blocker_is_one_line() {
        let blocker = Blocker {
            pid: Some(42),
            user: Some("ann".into()),
            state: Some("idle in transaction".into()),
            seconds: Some(300),
            query: Some("SELECT 1".into()),
        };
        assert_eq!(
            blocker_line(&blocker),
            "pid 42, ann, idle in transaction, 5 min: SELECT 1"
        );
    }

    #[test]
    fn the_lookups_only_read() {
        let entries = forecast("ALTER TABLE \"it's\".t ADD COLUMN x int; DROP INDEX i", 17);
        let sql = facts_sql(&wanted(&entries));
        assert!(sql.contains("'it''s'::pg_catalog.text"), "{sql}");
        nexql_desktop_engine::ensure_read_only(&sql).unwrap();
        let sql = blockers_sql(&[(0, "1,2".into(), Some(LockMode::Share))], Some(7));
        nexql_desktop_engine::ensure_read_only(&sql).unwrap();
    }
}
