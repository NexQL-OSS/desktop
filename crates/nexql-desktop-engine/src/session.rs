use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, pin_mut};
use nexql_conn::ConnectionParams;
use nexql_conn::tls::{build_rustls_connector, connection_needs_tls, pg_config_from_params};
use nexql_policy::{AccessMode, PolicyError, SqlDecision, parse_statement, validate_readonly_sql};
use pg_query::protobuf::node::Node as NodeEnum;
use pg_query::protobuf::{ReindexObjectType, TransactionStmtKind};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_postgres::{
    AsyncMessage, CancelToken, Client, Config, Connection, NoTls, SimpleQueryMessage, Socket,
    types::Type,
};
use uuid::Uuid;

use crate::catalog::quote_ident;
use crate::columnar::{ColumnSchema, PAGE_SIZE, ResultPage};
use crate::copy_stream::CopyChunk;
use crate::error::EngineError;
use crate::pooler::{PoolerCapabilities, PoolerMode, resolve_pooler_capabilities};
use crate::splitter::{SqlStatement, split_statements};
use crate::ssh::TunnelHandle;

/// Asynchronous server event emitted over a pinned session's event bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    Notice {
        severity: String,
        message: String,
    },
    Notification {
        channel: String,
        payload: String,
        process_id: i32,
    },
    Disconnected(String),
}

/// Streaming execution event emitted per running script/query.
///
/// Every statement that returns rows produces its own result set, identified by
/// the statement `index`.
#[derive(Debug, Clone)]
pub enum QueryEvent {
    StatementStarted {
        index: usize,
        sql: String,
    },
    Columns {
        index: usize,
        schema: Vec<ColumnSchema>,
    },
    Page {
        index: usize,
        page: ResultPage,
    },
    /// The statement produced more rows than its row limit, so only the first
    /// `limit` rows were kept.
    Truncated {
        index: usize,
        limit: usize,
    },
    CommandComplete {
        index: usize,
        rows_affected: u64,
    },
    Finished,
}

/// Whether statements in WRITE/ADMIN commit on their own or stay in an open
/// transaction until the user commits or rolls back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitMode {
    #[default]
    Auto,
    Manual,
}

/// Per-run execution options for [`PinnedSession::execute_script_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScriptOptions {
    /// Keep at most this many rows per result set (`None` = unlimited).
    pub max_rows: Option<usize>,
    /// Stop reading rows once `max_rows` is reached, by using a cursor for
    /// read-only SELECTs. Off runs the statement to its end and drops rows
    /// over the limit, so side effects still happen for every row.
    pub stop_early: bool,
    /// Auto-commit or manual-commit for WRITE/ADMIN statements.
    pub commit_mode: CommitMode,
    /// Temporarily disable the session's `statement_timeout` (for long-running
    /// maintenance such as `VACUUM` or `REINDEX`).
    pub bypass_timeout: bool,
}

/// Whether a run was asked to stop. The server only stops what it is running
/// at that moment, and a run takes several round trips, so a request that
/// arrives between two of them has to be remembered here.
#[derive(Default)]
pub struct StopFlag {
    asked: AtomicBool,
    sending: tokio::sync::Mutex<()>,
}

impl StopFlag {
    fn check(&self) -> Result<(), EngineError> {
        if self.asked.load(Ordering::SeqCst) {
            return Err(EngineError::Cancelled);
        }
        Ok(())
    }

    /// Waits for a request that is still on its way to the server, which would
    /// otherwise stop the next query of this connection.
    pub(crate) async fn settle(&self) {
        if self.asked.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.sending.lock()).await;
        }
    }
}

type ActiveQuery = (CancelToken, ConnectionParams, Arc<StopFlag>);

/// Registry tracking active `CancelToken`s by query ID for out-of-band cancellation.
#[derive(Clone, Default)]
pub struct ActiveQueryRegistry {
    tokens: Arc<Mutex<HashMap<Uuid, ActiveQuery>>>,
}

impl ActiveQueryRegistry {
    pub fn register(
        &self,
        id: Uuid,
        token: CancelToken,
        params: ConnectionParams,
    ) -> Arc<StopFlag> {
        let stop = Arc::new(StopFlag::default());
        if let Ok(mut guard) = self.tokens.lock() {
            guard.insert(id, (token, params, stop.clone()));
        }
        stop
    }

    pub fn unregister(&self, id: Uuid) {
        if let Ok(mut guard) = self.tokens.lock() {
            guard.remove(&id);
        }
    }

    fn active(&self, id: Uuid) -> Result<Option<ActiveQuery>, EngineError> {
        let guard = self
            .tokens
            .lock()
            .map_err(|_| EngineError::Postgres("query registry lock poisoned".into()))?;
        Ok(guard.get(&id).cloned())
    }

    /// Cancels an active query over an out-of-band PostgreSQL cancel socket.
    /// The server ignores a request that arrives just before the statement
    /// does, so it is repeated for a while until the run has ended.
    pub async fn cancel(&self, id: Uuid) -> Result<bool, EngineError> {
        const TRIES: usize = 8;
        const PAUSE: Duration = Duration::from_millis(250);
        for attempt in 0..TRIES {
            if attempt > 0 {
                tokio::time::sleep(PAUSE).await;
            }
            let Some((token, params, stop)) = self.active(id)? else {
                return Ok(attempt > 0);
            };
            let _sending = stop.sending.lock().await;
            // The run may have ended while this waited.
            if self.active(id)?.is_none() {
                return Ok(attempt > 0);
            }
            stop.asked.store(true, Ordering::SeqCst);
            let sent = if connection_needs_tls(&params) {
                let tls = build_rustls_connector(&params)?;
                token.cancel_query(tls).await
            } else {
                token.cancel_query(NoTls).await
            };
            // Only the first one is worth reporting.
            if attempt == 0 {
                sent?;
            }
        }
        Ok(true)
    }
}

fn was_cancelled(err: &EngineError) -> bool {
    matches!(err, EngineError::Database(info) if info.code == "57014")
}

/// Rejects any statement that is not allowed while the session is in READ mode.
pub fn ensure_read_only(sql: &str) -> Result<(), EngineError> {
    let why = match validate_readonly_sql(sql) {
        Ok(SqlDecision::Allow) => return Ok(()),
        Ok(SqlDecision::Reject) => "can change data or server state".to_string(),
        // The reasons name the MCP server's access modes ("function x is
        // blocked in every access mode"); here only READ is limited.
        Err(PolicyError::SqlRejected(reason)) if !sql.trim().is_empty() => {
            let what = reason.split(" is ").next().unwrap_or_default();
            format!("uses {what}, which can reach outside a read-only query")
        }
        // Valid SQL, but nested past what the check can read.
        Err(PolicyError::SqlParse(_)) if pg_query::split_with_parser(sql).is_ok() => {
            "is too deeply nested to check".to_string()
        }
        Err(err) => return Err(err.into()),
    };
    let first_line = sql.trim().lines().next().unwrap_or_default();
    let preview: String = first_line.chars().take(80).collect();
    Err(EngineError::ReadOnlyBlocked(format!(
        "`{preview}` {why}. Only plain SELECT, EXPLAIN and SHOW run in READ mode; switch to \
         WRITE to run it"
    )))
}

/// The newest PostgreSQL whose syntax the bundled parser knows.
pub const PARSER_MAJOR: u32 = 18;

/// The major version in a server version such as `17.2` or `19beta1 (Debian ...)`.
pub fn major_version(version: &str) -> Option<u32> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .find(|digits| !digits.is_empty())?
        .parse()
        .ok()
}

/// [`ensure_read_only`] for a server of version `server_major`. A newer server
/// may know syntax this parser does not, so SQL that does not parse is not
/// called wrong there.
fn ensure_read_only_on(sql: &str, server_major: Option<u32>) -> Result<(), EngineError> {
    match ensure_read_only(sql) {
        Err(EngineError::Policy(PolicyError::SqlParse(why)))
            if server_major.is_some_and(|major| major > PARSER_MAJOR) =>
        {
            Err(EngineError::ReadOnlyBlocked(format!(
                "This does not parse as PostgreSQL {PARSER_MAJOR} ({why}), the newest syntax \
                 NexQL can check. If it is newer syntax, switch to WRITE to run it"
            )))
        }
        checked => checked,
    }
}

/// What a statement does to the session's transaction state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxnEffect {
    Opens,
    Closes,
    Unchanged,
}

fn parsed_root(sql: &str) -> Option<NodeEnum> {
    let parsed = parse_statement(sql).ok()?;
    parsed.protobuf.stmts.into_iter().next()?.stmt?.node
}

fn transaction_effect(root: Option<&NodeEnum>) -> TxnEffect {
    let Some(NodeEnum::TransactionStmt(txn)) = root else {
        return TxnEffect::Unchanged;
    };
    match TransactionStmtKind::try_from(txn.kind) {
        Ok(TransactionStmtKind::TransStmtBegin | TransactionStmtKind::TransStmtStart) => {
            TxnEffect::Opens
        }
        Ok(
            TransactionStmtKind::TransStmtCommit
            | TransactionStmtKind::TransStmtRollback
            | TransactionStmtKind::TransStmtPrepare,
        ) => {
            if txn.chain {
                TxnEffect::Opens
            } else {
                TxnEffect::Closes
            }
        }
        _ => TxnEffect::Unchanged,
    }
}

fn is_rollback_to_savepoint(root: Option<&NodeEnum>) -> bool {
    let Some(NodeEnum::TransactionStmt(txn)) = root else {
        return false;
    };
    matches!(
        TransactionStmtKind::try_from(txn.kind),
        Ok(TransactionStmtKind::TransStmtRollbackTo)
    )
}

/// Returns the statement kind when PostgreSQL forbids running it inside a
/// transaction block (`VACUUM`, `CREATE DATABASE`, `CREATE INDEX CONCURRENTLY`,
/// etc.).
pub fn cannot_run_in_transaction(root: Option<&NodeEnum>) -> Option<&'static str> {
    match root? {
        NodeEnum::VacuumStmt(v) if v.is_vacuumcmd => Some("VACUUM"),
        NodeEnum::CreatedbStmt(_) => Some("CREATE DATABASE"),
        NodeEnum::DropdbStmt(_) => Some("DROP DATABASE"),
        NodeEnum::CreateTableSpaceStmt(_) => Some("CREATE TABLESPACE"),
        NodeEnum::DropTableSpaceStmt(_) => Some("DROP TABLESPACE"),
        NodeEnum::IndexStmt(idx) if idx.concurrent => Some("CREATE INDEX CONCURRENTLY"),
        NodeEnum::DropStmt(drop) if drop.concurrent => Some("DROP INDEX CONCURRENTLY"),
        NodeEnum::ReindexStmt(r) => {
            let concurrent = r.params.iter().any(|p| {
                matches!(
                    &p.node,
                    Some(NodeEnum::DefElem(d)) if d.defname.eq_ignore_ascii_case("concurrently")
                )
            });
            if concurrent {
                Some("REINDEX CONCURRENTLY")
            } else if matches!(
                ReindexObjectType::try_from(r.kind),
                Ok(ReindexObjectType::ReindexObjectDatabase
                    | ReindexObjectType::ReindexObjectSystem)
            ) {
                Some("REINDEX DATABASE")
            } else {
                None
            }
        }
        NodeEnum::ClusterStmt(c) if c.relation.is_none() => Some("CLUSTER"),
        NodeEnum::DiscardStmt(_) => Some("DISCARD"),
        NodeEnum::AlterSystemStmt(_) => Some("ALTER SYSTEM"),
        NodeEnum::CreateSubscriptionStmt(_) => Some("CREATE SUBSCRIPTION"),
        NodeEnum::DropSubscriptionStmt(_) => Some("DROP SUBSCRIPTION"),
        _ => None,
    }
}

/// Long-running maintenance or bulk statements that should not be cut off by
/// the profile's interactive `statement_timeout_ms`.
fn is_long_running_maintenance(root: Option<&NodeEnum>) -> bool {
    matches!(
        root,
        Some(
            NodeEnum::VacuumStmt(_)
                | NodeEnum::ReindexStmt(_)
                | NodeEnum::ClusterStmt(_)
                | NodeEnum::CopyStmt(_)
        )
    )
}

/// Reads from the cursor of `sql`. The server shows the statement that is
/// running, so `sql` goes with it: `FETCH` alone says nothing to whoever looks
/// at the server's sessions or its log.
fn cursor_fetch_sql(name: &str, limit: u64, sql: &str) -> String {
    let shown = sql.trim().replace("*/", "* /").replace("/*", "/ *");
    format!("/* {shown} */ FETCH {limit} FROM {name}")
}

/// Builds a `DECLARE ... CURSOR FOR` statement for a plain read-only `SELECT`,
/// keeping any trailing line comments safe.
fn cursor_declare_sql(cursor: &str, sql: &str) -> String {
    let body = sql.trim().trim_end_matches(';').trim_end();
    format!("DECLARE {cursor} CURSOR FOR\n{body}\n")
}

/// Applies responsive TCP keepalives when the PostgreSQL config kept the
/// 2-hour OS default and did not disable keepalives.
fn apply_default_keepalives(pg_cfg: &mut Config) {
    if !pg_cfg.get_keepalives() {
        return;
    }
    const DEFAULT_IDLE: Duration = Duration::from_secs(2 * 60 * 60);
    if pg_cfg.get_keepalives_idle() == DEFAULT_IDLE {
        pg_cfg.keepalives_idle(Duration::from_secs(30));
    }
    if pg_cfg.get_keepalives_interval().is_none() {
        pg_cfg.keepalives_interval(Duration::from_secs(10));
    }
    if pg_cfg.get_keepalives_retries().is_none() {
        pg_cfg.keepalives_retries(3);
    }
}

fn may_return_rows(root: Option<&NodeEnum>) -> bool {
    matches!(
        root,
        Some(
            NodeEnum::SelectStmt(_)
                | NodeEnum::InsertStmt(_)
                | NodeEnum::UpdateStmt(_)
                | NodeEnum::DeleteStmt(_)
        )
    )
}

/// Statements whose result types can be read with SQL-level `PREPARE` behind
/// a transaction pooler: a SELECT (or VALUES) that does not create a table.
fn describable_select(root: Option<&NodeEnum>) -> bool {
    matches!(root, Some(NodeEnum::SelectStmt(select)) if select.into_clause.is_none())
}

/// One simple-query message that prepares `sql` under `name`, reads its result
/// types and deallocates it again.
///
/// Transaction poolers such as PgBouncer give a client a server only for one
/// transaction, so the protocol-level named statements that
/// `tokio_postgres::Client::prepare` creates cannot be relied on. A single
/// simple-query message runs on one server from start to end, so the statement
/// exists exactly as long as it is needed. Nothing is executed: `PREPARE` only
/// parses and plans. The result types are read through `to_jsonb` so servers
/// before PostgreSQL 16 (no `result_types` column) return no rows instead of
/// failing and leaving the statement behind.
fn describe_types_sql(name: &str, sql: &str) -> String {
    format!(
        "PREPARE {name} AS\n{sql}\n;\n\
         SELECT t.typname \
         FROM pg_catalog.pg_prepared_statements p \
         CROSS JOIN LATERAL pg_catalog.jsonb_array_elements_text(\
             pg_catalog.to_jsonb(p) -> 'result_types') WITH ORDINALITY AS r(type_name, ord) \
         JOIN pg_catalog.pg_type t ON t.oid = r.type_name::pg_catalog.regtype \
         WHERE p.name = '{name}' \
         ORDER BY r.ord;\n\
         DEALLOCATE {name}"
    )
}

/// Type names, in result column order, from the rows of [`describe_types_sql`].
fn described_type_names(messages: &[SimpleQueryMessage]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            SimpleQueryMessage::Row(row) => row.get(0).map(str::to_string),
            _ => None,
        })
        .collect()
}

/// Dedicated, non-pooled PostgreSQL session bound to one interactive SQL tab.
pub struct PinnedSession {
    pub(crate) params: ConnectionParams,
    pub(crate) client: Client,
    capabilities: PoolerCapabilities,
    events_tx: broadcast::Sender<ServerEvent>,
    driver_task: JoinHandle<()>,
    /// `server_version` as the server reported it while connecting.
    server_version: Option<String>,
    pub(crate) registry: ActiveQueryRegistry,
    /// Serializes work so READ-mode wrapper transactions never interleave.
    pub(crate) run_lock: tokio::sync::Mutex<()>,
    in_transaction: AtomicBool,
    tx_aborted: AtomicBool,
    /// Profile's `statement_timeout_ms` (`0` = unlimited).
    statement_timeout_ms: AtomicU32,
    _tunnel: Option<TunnelHandle>,
}

fn spawn_driver<S, T>(
    mut conn: Connection<S, T>,
    tx: broadcast::Sender<ServerEvent>,
) -> JoinHandle<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut reported_disconnect = false;
        while let Some(msg_res) = futures_util::future::poll_fn(|cx| conn.poll_message(cx)).await {
            match msg_res {
                Ok(AsyncMessage::Notice(n)) => {
                    let _ = tx.send(ServerEvent::Notice {
                        severity: n.severity().to_string(),
                        message: n.message().to_string(),
                    });
                }
                Ok(AsyncMessage::Notification(notif)) => {
                    let _ = tx.send(ServerEvent::Notification {
                        channel: notif.channel().to_string(),
                        payload: notif.payload().to_string(),
                        process_id: notif.process_id(),
                    });
                }
                Ok(_) => {}
                Err(e) => {
                    let _ = tx.send(ServerEvent::Disconnected(e.to_string()));
                    reported_disconnect = true;
                    break;
                }
            }
        }
        if !reported_disconnect {
            let _ = tx.send(ServerEvent::Disconnected(
                "the server closed the connection".into(),
            ));
        }
    })
}

/// A connected client, the task that drives it and the server's version.
type OpenedClient = (Client, JoinHandle<()>, Option<String>);

fn start<S, T>(
    client: Client,
    conn: Connection<S, T>,
    events_tx: &broadcast::Sender<ServerEvent>,
) -> OpenedClient
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let version = conn.parameter("server_version").map(str::to_string);
    (client, spawn_driver(conn, events_tx.clone()), version)
}

async fn open_client(
    pg_cfg: Config,
    params: &ConnectionParams,
    events_tx: &broadcast::Sender<ServerEvent>,
) -> Result<OpenedClient, EngineError> {
    if connection_needs_tls(params) {
        let tls = build_rustls_connector(params)?;
        let (client, conn) = pg_cfg.connect(tls).await?;
        return Ok(start::<Socket, _>(client, conn, events_tx));
    }
    if matches!(
        params
            .sslmode
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("disable")
    ) {
        let (client, conn) = pg_cfg.connect(NoTls).await?;
        return Ok(start::<Socket, _>(client, conn, events_tx));
    }

    // `prefer` / `allow` / unset: attempt TLS first (matching libpq `prefer`)
    // and fall back to plaintext if the server refuses SSL negotiation.
    let mut tls_params = params.clone();
    tls_params.sslmode = Some("require".to_string());
    if let Ok(tls) = build_rustls_connector(&tls_params) {
        match pg_cfg.clone().connect(tls).await {
            Ok((client, conn)) => {
                return Ok(start::<Socket, _>(client, conn, events_tx));
            }
            Err(err) if err.as_db_error().is_some() => return Err(err.into()),
            Err(_) => {}
        }
    }
    let (client, conn) = pg_cfg.connect(NoTls).await?;
    Ok(start::<Socket, _>(client, conn, events_tx))
}

impl PinnedSession {
    pub async fn connect(
        params: ConnectionParams,
        pooler_mode: PoolerMode,
        registry: ActiveQueryRegistry,
    ) -> Result<Self, EngineError> {
        Self::connect_with_tunnel(params, pooler_mode, registry, None).await
    }

    /// Connects, optionally routing through an already-open SSH tunnel. The
    /// original host name is kept for TLS certificate verification.
    pub async fn connect_with_tunnel(
        params: ConnectionParams,
        pooler_mode: PoolerMode,
        registry: ActiveQueryRegistry,
        tunnel: Option<TunnelHandle>,
    ) -> Result<Self, EngineError> {
        let capabilities =
            resolve_pooler_capabilities(pooler_mode, params.host.as_deref(), params.port);

        let mut effective = params.clone();
        if let Some(ref t) = tunnel {
            effective.url = None;
            effective.port = Some(t.local_addr().port());
        }
        let mut pg_cfg = pg_config_from_params(&effective)?;
        if tunnel.is_some() {
            pg_cfg.hostaddr(IpAddr::V4(Ipv4Addr::LOCALHOST));
        }
        pg_cfg.application_name("NexQL Desktop");
        pg_cfg.connect_timeout(Duration::from_secs(20));
        apply_default_keepalives(&mut pg_cfg);

        let (events_tx, _) = broadcast::channel(1024);
        let (client, driver_task, server_version) =
            open_client(pg_cfg, &effective, &events_tx).await?;

        Ok(Self {
            params: effective,
            client,
            capabilities,
            events_tx,
            driver_task,
            server_version,
            registry,
            run_lock: tokio::sync::Mutex::new(()),
            in_transaction: AtomicBool::new(false),
            tx_aborted: AtomicBool::new(false),
            statement_timeout_ms: AtomicU32::new(0),
            _tunnel: tunnel,
        })
    }

    /// Connection parameters as dialled. Behind an SSH tunnel the port is the
    /// local forwarder's.
    pub fn params(&self) -> &ConnectionParams {
        &self.params
    }

    /// Sets `statement_timeout` (in milliseconds; `0` disables) on this session.
    /// In transaction pooler mode (ADR-009), session-level `SET` is skipped and
    /// `SET LOCAL` is applied inside each transaction instead.
    pub async fn apply_statement_timeout(&self, timeout_ms: u32) -> Result<(), EngineError> {
        let _guard = self.run_lock.lock().await;
        self.statement_timeout_ms
            .store(timeout_ms, Ordering::SeqCst);
        if self.capabilities.supports_session_set {
            self.client
                .batch_execute(&format!("SET statement_timeout = {timeout_ms}"))
                .await?;
        }
        Ok(())
    }

    /// The configured `statement_timeout` in milliseconds (`0` = unlimited).
    pub fn statement_timeout_ms(&self) -> u32 {
        self.statement_timeout_ms.load(Ordering::SeqCst)
    }

    /// The server's major version, or a pooler's idea of it.
    pub fn server_major(&self) -> Option<u32> {
        self.server_version.as_deref().and_then(major_version)
    }

    /// True once the underlying PostgreSQL client connection has closed.
    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    pub fn is_tunneled(&self) -> bool {
        self._tunnel.is_some()
    }

    /// What carries the connection ("SSH" or "proxy"), if anything does.
    pub fn tunnel_label(&self) -> Option<&'static str> {
        self._tunnel.as_ref().map(TunnelHandle::label)
    }

    pub fn capabilities(&self) -> PoolerCapabilities {
        self.capabilities
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<ServerEvent> {
        self.events_tx.subscribe()
    }

    /// Subscribes this session to `channel`, named exactly. Listening changes
    /// no data, so it is allowed in every access mode.
    pub async fn listen(&self, channel: &str) -> Result<(), EngineError> {
        if !self.capabilities.supports_listen {
            return Err(EngineError::Unsupported(
                "LISTEN does not work through a transaction pooler".into(),
            ));
        }
        let _guard = self.run_lock.lock().await;
        self.client
            .batch_execute(&format!("LISTEN {}", quote_ident(channel)))
            .await?;
        Ok(())
    }

    pub async fn unlisten(&self, channel: &str) -> Result<(), EngineError> {
        let _guard = self.run_lock.lock().await;
        self.client
            .batch_execute(&format!("UNLISTEN {}", quote_ident(channel)))
            .await?;
        Ok(())
    }

    /// Sends a notification, with the channel and payload as parameters. The
    /// caller checks that the access mode allows it.
    pub async fn notify(&self, channel: &str, payload: &str) -> Result<(), EngineError> {
        let _guard = self.run_lock.lock().await;
        if self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }
        // Unnamed, which a transaction pooler also accepts.
        self.client
            .query_typed(
                "SELECT pg_notify($1, $2)",
                &[(&channel, Type::TEXT), (&payload, Type::TEXT)],
            )
            .await?;
        Ok(())
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.client.cancel_token()
    }

    /// True while a transaction opened by the user's own SQL (or Manual commit
    /// mode) is still open.
    pub fn in_transaction(&self) -> bool {
        self.in_transaction.load(Ordering::SeqCst)
    }

    /// True while the open transaction is in PostgreSQL's aborted state
    /// (`25P02`) and must be rolled back.
    pub fn tx_aborted(&self) -> bool {
        self.tx_aborted.load(Ordering::SeqCst)
    }

    /// Executes a SQL script statement by statement, streaming
    /// [`PAGE_SIZE`]-row [`ResultPage`] chunks over `tx`.
    ///
    /// In READ mode every statement is validated before any of them runs, and
    /// each one executes inside a server-side `READ ONLY` transaction.
    pub async fn execute_script(
        &self,
        query_id: Uuid,
        script: &str,
        access_mode: AccessMode,
        tx: mpsc::Sender<QueryEvent>,
    ) -> Result<(), EngineError> {
        self.execute_script_with_options(
            query_id,
            script,
            access_mode,
            ScriptOptions::default(),
            tx,
        )
        .await
    }

    /// Executes a SQL script with per-run limits and commit mode.
    pub async fn execute_script_with_options(
        &self,
        query_id: Uuid,
        script: &str,
        access_mode: AccessMode,
        options: ScriptOptions,
        tx: mpsc::Sender<QueryEvent>,
    ) -> Result<(), EngineError> {
        let statements = split_statements(script)?;
        if access_mode == AccessMode::Read {
            for stmt in &statements {
                ensure_read_only_on(&stmt.sql, self.server_major())?;
            }
        }

        let _guard = self.run_lock.lock().await;
        if self.client.is_closed() {
            self.in_transaction.store(false, Ordering::SeqCst);
            self.tx_aborted.store(false, Ordering::SeqCst);
            return Err(EngineError::ConnectionLost(
                "the connection to the server was closed".into(),
            ));
        }
        if access_mode == AccessMode::Read && self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }

        let stop =
            self.registry
                .register(query_id, self.client.cancel_token(), self.params.clone());
        let was_in_transaction = self.in_transaction();

        let mut result = Ok(());
        for stmt in &statements {
            result = if let Err(cancelled) = stop.check() {
                Err(cancelled)
            } else if access_mode == AccessMode::Read {
                self.run_read_only(stmt, options, &stop, &tx).await
            } else {
                self.run_tracked(stmt, options, &stop, &tx).await
            };
            if let Err(ref err) = result {
                if err.is_connection_lost() {
                    self.in_transaction.store(false, Ordering::SeqCst);
                    self.tx_aborted.store(false, Ordering::SeqCst);
                } else if was_in_transaction
                    && self.in_transaction()
                    && matches!(err, EngineError::Database(_))
                {
                    self.tx_aborted.store(true, Ordering::SeqCst);
                }
                break;
            }
        }

        // A script that opened a transaction and then failed must not leave
        // the connection stuck in "current transaction is aborted".
        let connection_lost = result.as_ref().is_err_and(EngineError::is_connection_lost);
        if result.is_err() && !connection_lost && !was_in_transaction && self.in_transaction() {
            let _ = self.clean_up("ROLLBACK", &stop).await;
            self.in_transaction.store(false, Ordering::SeqCst);
            self.tx_aborted.store(false, Ordering::SeqCst);
        }

        self.registry.unregister(query_id);
        stop.settle().await;
        result?;
        let _ = tx.send(QueryEvent::Finished).await;
        Ok(())
    }

    /// Runs what puts the connection back in order after a statement: a
    /// `ROLLBACK`, or a setting that was changed for it. A request to cancel
    /// that was meant for the statement can hit this instead, which would leave
    /// the connection in a failed transaction. So none is sent meanwhile, and
    /// one that was already on its way does not count.
    pub(crate) async fn clean_up(&self, sql: &str, stop: &StopFlag) -> Result<(), EngineError> {
        const TRIES: usize = 5;
        let _quiet = tokio::time::timeout(Duration::from_secs(2), stop.sending.lock()).await;
        let mut done = Ok(());
        for _ in 0..TRIES {
            done = self
                .client
                .batch_execute(sql)
                .await
                .map_err(EngineError::from);
            if !done.as_ref().is_err_and(was_cancelled) {
                break;
            }
        }
        done
    }

    /// Opens a transaction, or leaves none behind.
    async fn begin(&self, sql: &str, stop: &StopFlag) -> Result<(), EngineError> {
        let begun = self
            .client
            .batch_execute(sql)
            .await
            .map_err(EngineError::from);
        if begun.as_ref().is_err_and(|e| !e.is_connection_lost()) {
            let _ = self.clean_up("ROLLBACK", stop).await;
        }
        begun
    }

    async fn run_read_only(
        &self,
        stmt: &SqlStatement,
        options: ScriptOptions,
        stop: &StopFlag,
        tx: &mpsc::Sender<QueryEvent>,
    ) -> Result<(), EngineError> {
        let root = parsed_root(&stmt.sql);
        let timeout_ms = self.statement_timeout_ms();
        let bypass_timeout = options.bypass_timeout || is_long_running_maintenance(root.as_ref());
        self.begin("BEGIN TRANSACTION READ ONLY", stop).await?;
        let setup = if bypass_timeout && timeout_ms > 0 {
            self.client
                .batch_execute("SET LOCAL statement_timeout = 0")
                .await
                .map_err(EngineError::from)
        } else if !self.capabilities.supports_session_set && timeout_ms > 0 {
            self.client
                .batch_execute(&format!("SET LOCAL statement_timeout = {timeout_ms}"))
                .await
                .map_err(EngineError::from)
        } else {
            Ok(())
        };
        let result = match setup {
            Ok(()) => {
                self.run_statement(stmt, root, options, true, stop, tx)
                    .await
            }
            Err(err) => Err(err),
        };
        if result.as_ref().is_err_and(EngineError::is_connection_lost) {
            return result;
        }
        let ended = self.clean_up("ROLLBACK", stop).await;
        result?;
        ended?;
        Ok(())
    }

    async fn run_tracked(
        &self,
        stmt: &SqlStatement,
        options: ScriptOptions,
        stop: &StopFlag,
        tx: &mpsc::Sender<QueryEvent>,
    ) -> Result<(), EngineError> {
        let root = parsed_root(&stmt.sql);
        if !self.capabilities.supports_listen && matches!(root, Some(NodeEnum::ListenStmt(_))) {
            return Err(EngineError::Unsupported(
                "LISTEN does not work through a transaction pooler".into(),
            ));
        }
        let effect = transaction_effect(root.as_ref());
        let no_tx = cannot_run_in_transaction(root.as_ref());
        let bypass_timeout = options.bypass_timeout || is_long_running_maintenance(root.as_ref());
        let timeout_ms = self.statement_timeout_ms();

        if let Some(what) = no_tx {
            if self.in_transaction() {
                return Err(EngineError::Unsupported(format!(
                    "{what} cannot run inside a transaction. Commit or roll back the open transaction first"
                )));
            }
            let reset_timeout =
                bypass_timeout && self.capabilities.supports_session_set && timeout_ms > 0;
            if reset_timeout {
                self.client
                    .batch_execute("SET statement_timeout = 0")
                    .await?;
            }
            let result = self
                .run_statement(stmt, root, options, false, stop, tx)
                .await;
            if reset_timeout && !result.as_ref().is_err_and(EngineError::is_connection_lost) {
                let _ = self
                    .clean_up(&format!("SET statement_timeout = {timeout_ms}"), stop)
                    .await;
            }
            return result;
        }

        if options.commit_mode == CommitMode::Manual
            && !self.in_transaction()
            && effect == TxnEffect::Unchanged
        {
            self.begin("BEGIN", stop).await?;
            self.in_transaction.store(true, Ordering::SeqCst);
            self.tx_aborted.store(false, Ordering::SeqCst);
            if !self.capabilities.supports_session_set && timeout_ms > 0 && !bypass_timeout {
                self.client
                    .batch_execute(&format!("SET LOCAL statement_timeout = {timeout_ms}"))
                    .await?;
            }
        }

        if self.in_transaction() {
            let rollback_to = is_rollback_to_savepoint(root.as_ref());
            let reset_timeout = bypass_timeout
                && self.capabilities.supports_session_set
                && timeout_ms > 0
                && !self.tx_aborted();
            if reset_timeout {
                self.client
                    .batch_execute("SET statement_timeout = 0")
                    .await?;
            }
            let result = self
                .run_statement(stmt, root, options, true, stop, tx)
                .await;
            // After an error the rollback brings the old value back.
            if reset_timeout && matches!(result, Ok(()) | Err(EngineError::Cancelled)) {
                let _ = self
                    .clean_up(&format!("SET statement_timeout = {timeout_ms}"), stop)
                    .await;
            }
            match effect {
                TxnEffect::Opens if result.is_ok() => {
                    self.in_transaction.store(true, Ordering::SeqCst);
                    self.tx_aborted.store(false, Ordering::SeqCst);
                    if !self.capabilities.supports_session_set && timeout_ms > 0 {
                        let _ = self
                            .client
                            .batch_execute(&format!("SET LOCAL statement_timeout = {timeout_ms}"))
                            .await;
                    }
                }
                TxnEffect::Closes => {
                    // Cancelled before it did anything: the server is left
                    // with a failed transaction that can only be rolled back.
                    if result.as_ref().is_err_and(was_cancelled) {
                        let _ = self.clean_up("ROLLBACK", stop).await;
                    }
                    self.in_transaction.store(false, Ordering::SeqCst);
                    self.tx_aborted.store(false, Ordering::SeqCst);
                }
                _ if rollback_to && result.is_ok() => {
                    self.tx_aborted.store(false, Ordering::SeqCst);
                }
                _ => {}
            }
            return result;
        }

        // Not in a transaction and not auto-opening one (Auto commit, or typed
        // BEGIN / COMMIT / ROLLBACK).
        if effect != TxnEffect::Unchanged {
            let result = self
                .run_statement(stmt, root, options, false, stop, tx)
                .await;
            match effect {
                TxnEffect::Opens if result.is_ok() => {
                    self.in_transaction.store(true, Ordering::SeqCst);
                    self.tx_aborted.store(false, Ordering::SeqCst);
                    if !self.capabilities.supports_session_set && timeout_ms > 0 {
                        let _ = self
                            .client
                            .batch_execute(&format!("SET LOCAL statement_timeout = {timeout_ms}"))
                            .await;
                    }
                }
                TxnEffect::Closes => {
                    // Cancelled before it did anything: the server is left
                    // with a failed transaction that can only be rolled back.
                    if result.as_ref().is_err_and(was_cancelled) {
                        let _ = self.clean_up("ROLLBACK", stop).await;
                    }
                    self.in_transaction.store(false, Ordering::SeqCst);
                    self.tx_aborted.store(false, Ordering::SeqCst);
                }
                _ => {}
            }
            return result;
        }

        let need_pooler_timeout =
            !self.capabilities.supports_session_set && timeout_ms > 0 && !bypass_timeout;
        let can_cursor = options.stop_early
            && options.max_rows.is_some_and(|n| n > 0)
            && describable_select(root.as_ref())
            && ensure_read_only(&stmt.sql).is_ok();
        if need_pooler_timeout || can_cursor {
            self.begin("BEGIN", stop).await?;
            let setup = if need_pooler_timeout {
                self.client
                    .batch_execute(&format!("SET LOCAL statement_timeout = {timeout_ms}"))
                    .await
                    .map_err(EngineError::from)
            } else {
                Ok(())
            };
            let result = match setup {
                Ok(()) => {
                    self.run_statement(stmt, root, options, can_cursor, stop, tx)
                        .await
                }
                Err(err) => Err(err),
            };
            if result.as_ref().is_err_and(EngineError::is_connection_lost) {
                return result;
            }
            if result.is_ok() {
                let committed = self.client.batch_execute("COMMIT").await;
                if committed.is_err() && !self.client.is_closed() {
                    let _ = self.clean_up("ROLLBACK", stop).await;
                }
                committed?;
            } else {
                let _ = self.clean_up("ROLLBACK", stop).await;
            }
            return result;
        }

        let reset_timeout =
            bypass_timeout && self.capabilities.supports_session_set && timeout_ms > 0;
        if reset_timeout {
            self.client
                .batch_execute("SET statement_timeout = 0")
                .await?;
        }
        let result = self
            .run_statement(stmt, root, options, false, stop, tx)
            .await;
        if reset_timeout && !result.as_ref().is_err_and(EngineError::is_connection_lost) {
            let _ = self
                .clean_up(&format!("SET statement_timeout = {timeout_ms}"), stop)
                .await;
        }
        result
    }

    async fn run_statement(
        &self,
        stmt: &SqlStatement,
        root: Option<NodeEnum>,
        options: ScriptOptions,
        // Only inside a transaction, where a cursor can live.
        can_use_cursor: bool,
        stop: &StopFlag,
        tx: &mpsc::Sender<QueryEvent>,
    ) -> Result<(), EngineError> {
        let _ = tx
            .send(QueryEvent::StatementStarted {
                index: stmt.index,
                sql: stmt.sql.clone(),
            })
            .await;

        // Values arrive as text (every PostgreSQL type renders correctly). A
        // prepare adds type names and source columns; it is skipped behind
        // transaction poolers, which cannot keep prepared statements.
        let described =
            if self.capabilities.supports_named_prepared && may_return_rows(root.as_ref()) {
                Some(self.client.prepare(&stmt.sql).await?)
            } else {
                None
            };
        // Behind a transaction pooler only the type names can be had, through
        // SQL-level PREPARE. Column origins are worked out later from the
        // statement itself (see `edit::infer_column_origins`).
        let pooled_types = if described.is_none()
            && !self.capabilities.supports_named_prepared
            && describable_select(root.as_ref())
        {
            let name = format!("nexql_describe_{}", Uuid::new_v4().simple());
            let messages = self
                .client
                .simple_query(&describe_types_sql(&name, &stmt.sql))
                .await?;
            described_type_names(&messages)
        } else {
            Vec::new()
        };

        // A COMMIT or ROLLBACK is always sent: its caller counts on it.
        let can_stop = transaction_effect(root.as_ref()) == TxnEffect::Unchanged;
        if can_stop {
            stop.check()?;
        }

        let cap = options.max_rows.filter(|&n| n > 0);
        let use_cursor = options.stop_early
            && cap.is_some()
            && can_use_cursor
            && describable_select(root.as_ref())
            && ensure_read_only(&stmt.sql).is_ok();
        let cursor = if use_cursor {
            let name = format!("nexql_lim_{}", Uuid::new_v4().simple());
            self.client
                .batch_execute(&cursor_declare_sql(&name, &stmt.sql))
                .await?;
            if let Err(cancelled) = stop.check() {
                let _ = self.client.batch_execute(&format!("CLOSE {name}")).await;
                return Err(cancelled);
            }
            Some(name)
        } else {
            None
        };
        let fetch_sql = cursor.as_ref().map(|name| {
            let fetch_limit = (cap.unwrap_or(0) as u64).saturating_add(1);
            cursor_fetch_sql(name, fetch_limit, &stmt.sql)
        });
        let query_text = fetch_sql.as_deref().unwrap_or(&stmt.sql);

        let mut schema: Vec<ColumnSchema> = Vec::new();
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        let mut page_index = 0usize;
        let mut affected = 0u64;
        let mut emitted = 0usize;
        let mut truncated = false;

        {
            let stream = self.client.simple_query_raw(query_text).await?;
            pin_mut!(stream);

            while let Some(message) = stream.next().await {
                match message? {
                    SimpleQueryMessage::RowDescription(columns) => {
                        // Ignored unless it lines up with the columns that came back.
                        let pooled_types =
                            (pooled_types.len() == columns.len()).then_some(&pooled_types);
                        schema = columns
                            .iter()
                            .enumerate()
                            .map(|(i, column)| {
                                let meta = described.as_ref().and_then(|s| s.columns().get(i));
                                ColumnSchema {
                                    name: column.name().to_string(),
                                    pg_type: meta
                                        .map(|c| c.type_().name().to_string())
                                        .or_else(|| pooled_types.map(|t| t[i].clone()))
                                        .unwrap_or_default(),
                                    table_oid: meta.and_then(|c| c.table_oid()).filter(|o| *o != 0),
                                    column_id: meta.and_then(|c| c.column_id()).filter(|c| *c > 0),
                                }
                            })
                            .collect();
                        let _ = tx
                            .send(QueryEvent::Columns {
                                index: stmt.index,
                                schema: schema.clone(),
                            })
                            .await;
                    }
                    SimpleQueryMessage::Row(row) => {
                        if cap.is_some_and(|limit| emitted >= limit) {
                            truncated = true;
                            continue;
                        }
                        let mut values = Vec::with_capacity(row.len());
                        for i in 0..row.len() {
                            values.push(row.try_get(i)?.map(str::to_string));
                        }
                        rows.push(values);
                        emitted += 1;
                        if rows.len() >= PAGE_SIZE {
                            let page = ResultPage::from_text_rows(
                                page_index,
                                &schema,
                                std::mem::take(&mut rows),
                            );
                            page_index += 1;
                            let _ = tx
                                .send(QueryEvent::Page {
                                    index: stmt.index,
                                    page,
                                })
                                .await;
                        }
                    }
                    SimpleQueryMessage::CommandComplete(count) => affected = count,
                    _ => {}
                }
            }
        }
        if let Some(name) = cursor {
            self.client.batch_execute(&format!("CLOSE {name}")).await?;
        }
        if !rows.is_empty() {
            let page = ResultPage::from_text_rows(page_index, &schema, rows);
            let _ = tx
                .send(QueryEvent::Page {
                    index: stmt.index,
                    page,
                })
                .await;
        }
        if truncated && let Some(limit) = cap {
            let _ = tx
                .send(QueryEvent::Truncated {
                    index: stmt.index,
                    limit,
                })
                .await;
        }
        let _ = tx
            .send(QueryEvent::CommandComplete {
                index: stmt.index,
                rows_affected: if use_cursor { emitted as u64 } else { affected },
            })
            .await;
        Ok(())
    }

    /// Runs one internal catalog or monitoring query inside a `READ ONLY`
    /// transaction and returns its rows as text.
    pub async fn query_rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, EngineError> {
        let _guard = self.run_lock.lock().await;
        if self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }
        self.client
            .batch_execute("BEGIN TRANSACTION READ ONLY")
            .await?;
        let timeout_ms = self.statement_timeout_ms();
        let setup = if !self.capabilities.supports_session_set && timeout_ms > 0 {
            self.client
                .batch_execute(&format!("SET LOCAL statement_timeout = {timeout_ms}"))
                .await
        } else {
            Ok(())
        };
        let result = match setup {
            Ok(()) => self.client.simple_query(sql).await,
            Err(err) => Err(err),
        };
        let ended = self.client.batch_execute("ROLLBACK").await;
        let messages = result?;
        ended?;
        let mut out = Vec::new();
        for message in messages {
            if let SimpleQueryMessage::Row(row) = message {
                let mut values = Vec::with_capacity(row.len());
                for i in 0..row.len() {
                    values.push(row.try_get(i)?.map(str::to_string));
                }
                out.push(values);
            }
        }
        Ok(out)
    }

    /// The server process of this session. Only settled while a transaction is
    /// open when a transaction pooler sits in between.
    pub async fn backend_pid(&self) -> Result<i32, EngineError> {
        let _guard = self.run_lock.lock().await;
        let row = self
            .client
            .query_one("SELECT pg_catalog.pg_backend_pid()", &[])
            .await?;
        Ok(row.try_get(0)?)
    }

    /// The tables of `schema` with their columns, constraints and indexes,
    /// read by the shared schema diff loader inside a `READ ONLY`
    /// transaction, like [`Self::query_rows`].
    pub async fn schema_snapshot(
        &self,
        schema: &str,
    ) -> Result<nexql_tools::schema_diff::SchemaSnapshot, EngineError> {
        let _guard = self.run_lock.lock().await;
        if self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }
        self.client
            .batch_execute("BEGIN TRANSACTION READ ONLY")
            .await?;
        let timeout_ms = self.statement_timeout_ms();
        if !self.capabilities.supports_session_set
            && timeout_ms > 0
            && let Err(err) = self
                .client
                .batch_execute(&format!("SET LOCAL statement_timeout = {timeout_ms}"))
                .await
        {
            let _ = self.client.batch_execute("ROLLBACK").await;
            return Err(err.into());
        }
        let result = nexql_tools::schema_diff::load_schema_snapshot(&self.client, schema).await;
        let ended = self.client.batch_execute("ROLLBACK").await;
        let snapshot = result.map_err(|e| EngineError::Unsupported(e.to_string()))?;
        ended?;
        Ok(snapshot)
    }

    /// Applies grid edits atomically. Every statement must change exactly one
    /// row, otherwise nothing is committed.
    pub async fn apply_edits(&self, statements: &[String]) -> Result<u64, EngineError> {
        let _guard = self.run_lock.lock().await;
        if self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }
        self.client.batch_execute("BEGIN").await?;
        let applied = async {
            for sql in statements {
                let messages = self.client.simple_query(sql).await?;
                let changed = messages
                    .iter()
                    .find_map(|m| match m {
                        SimpleQueryMessage::CommandComplete(n) => Some(*n),
                        _ => None,
                    })
                    .unwrap_or(0);
                if changed != 1 {
                    return Err(EngineError::Edit(format!(
                        "a statement matched {changed} rows instead of 1, so nothing was saved. \
                         Re-run the query and try again"
                    )));
                }
            }
            self.client.batch_execute("COMMIT").await?;
            Ok(statements.len() as u64)
        }
        .await;
        if applied.is_err() {
            let _ = self.client.batch_execute("ROLLBACK").await;
        }
        applied
    }

    /// Streams `COPY ... TO STDOUT` bytes directly into `writer`.
    /// Temporarily disables the session `statement_timeout` so large exports
    /// are not cut off.
    pub async fn copy_out_bytes(
        &self,
        copy_sql: &str,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> Result<u64, EngineError> {
        use tokio::io::AsyncWriteExt;
        let _guard = self.run_lock.lock().await;
        let timeout_ms = self.statement_timeout_ms();
        let reset_timeout =
            self.capabilities.supports_session_set && timeout_ms > 0 && !self.in_transaction();
        if reset_timeout {
            self.client
                .batch_execute("SET statement_timeout = 0")
                .await?;
        }
        let result = async {
            let stream = self.client.copy_out(copy_sql).await?;
            pin_mut!(stream);
            let mut total = 0u64;
            while let Some(chunk) = stream.next().await {
                let bytes = chunk?;
                total += bytes.len() as u64;
                writer.write_all(&bytes).await?;
            }
            writer.flush().await?;
            Ok::<u64, EngineError>(total)
        }
        .await;
        if reset_timeout && !result.as_ref().is_err_and(EngineError::is_connection_lost) {
            let _ = self
                .client
                .batch_execute(&format!("SET statement_timeout = {timeout_ms}"))
                .await;
        }
        result
    }

    /// Streams `COPY ... FROM STDIN` bytes from `reader`.
    /// Temporarily disables the session `statement_timeout` so large imports
    /// are not cut off.
    pub async fn copy_in_bytes(
        &self,
        copy_sql: &str,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
    ) -> Result<u64, EngineError> {
        let _guard = self.run_lock.lock().await;
        let timeout_ms = self.statement_timeout_ms();
        let reset_timeout =
            self.capabilities.supports_session_set && timeout_ms > 0 && !self.in_transaction();
        if reset_timeout {
            self.client
                .batch_execute("SET statement_timeout = 0")
                .await?;
        }
        let result = self.feed_copy(copy_sql, reader).await;
        if reset_timeout && !result.as_ref().is_err_and(EngineError::is_connection_lost) {
            let _ = self
                .client
                .batch_execute(&format!("SET statement_timeout = {timeout_ms}"))
                .await;
        }
        result
    }

    /// Sends `reader` to the server. When it fails, the unfinished sink tells
    /// the server to give the `COPY` up. The caller holds `run_lock`.
    async fn feed_copy(
        &self,
        copy_sql: &str,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
    ) -> Result<u64, EngineError> {
        use tokio::io::AsyncReadExt;
        let sink = self.client.copy_in(copy_sql).await?;
        pin_mut!(sink);
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            sink.send(Bytes::copy_from_slice(&buf[..n])).await?;
        }
        let rows = sink.finish().await?;
        Ok(rows)
    }

    /// Streams `COPY ... TO STDOUT` into `tx` from inside a `READ ONLY`
    /// transaction, after `settings` (`SET LOCAL ...`) were applied to it.
    /// The caller sends [`CopyChunk::End`] once this succeeded. Dropping the
    /// future leaves the transaction open, so use a session of its own when
    /// that can happen.
    pub async fn copy_out_read_only(
        &self,
        query_id: Uuid,
        settings: &str,
        copy_sql: &str,
        tx: &mpsc::Sender<CopyChunk>,
    ) -> Result<(), EngineError> {
        let _guard = self.run_lock.lock().await;
        if self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }
        let stop =
            self.registry
                .register(query_id, self.client.cancel_token(), self.params.clone());
        let result = async {
            self.client
                .batch_execute("BEGIN TRANSACTION READ ONLY")
                .await?;
            if self.statement_timeout_ms() > 0 {
                self.client
                    .batch_execute("SET LOCAL statement_timeout = 0")
                    .await?;
            }
            self.client.batch_execute(settings).await?;
            let stream = self.client.copy_out(copy_sql).await?;
            pin_mut!(stream);
            while let Some(chunk) = stream.next().await {
                if tx.send(CopyChunk::Data(chunk?)).await.is_err() {
                    return Err(EngineError::Unsupported("the rows are not wanted".into()));
                }
            }
            Ok(())
        }
        .await;
        let ended = self.clean_up("ROLLBACK", &stop).await;
        self.registry.unregister(query_id);
        stop.settle().await;
        result?;
        ended?;
        Ok(())
    }

    /// Runs `before` and then `COPY ... FROM STDIN` in one transaction:
    /// everything is kept, or nothing. `committing` is set just before the
    /// `COMMIT`, after which stopping can no longer undo it. Dropping the
    /// future leaves the transaction open, so use a session of its own when
    /// that can happen.
    pub async fn copy_in_transaction(
        &self,
        query_id: Uuid,
        before: &[String],
        copy_sql: &str,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
        committing: &AtomicBool,
    ) -> Result<u64, EngineError> {
        let _guard = self.run_lock.lock().await;
        if self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }
        let stop =
            self.registry
                .register(query_id, self.client.cancel_token(), self.params.clone());
        let result = async {
            self.client.batch_execute("BEGIN").await?;
            if self.statement_timeout_ms() > 0 {
                self.client
                    .batch_execute("SET LOCAL statement_timeout = 0")
                    .await?;
            }
            for sql in before {
                self.client.batch_execute(sql).await?;
            }
            let rows = self.feed_copy(copy_sql, reader).await?;
            committing.store(true, Ordering::SeqCst);
            self.client.batch_execute("COMMIT").await?;
            Ok::<u64, EngineError>(rows)
        }
        .await;
        if result.is_err() {
            let _ = self.clean_up("ROLLBACK", &stop).await;
        }
        self.registry.unregister(query_id);
        stop.settle().await;
        result
    }
}

impl Drop for PinnedSession {
    fn drop(&mut self) {
        self.driver_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_mode_rejects_every_kind_of_write() {
        for sql in [
            "DELETE FROM t",
            "DROP TABLE t",
            "UPDATE t SET a = 1",
            "INSERT INTO t VALUES (1)",
            "TRUNCATE t",
            "EXPLAIN (ANALYZE) INSERT INTO t VALUES (1)",
            "EXPLAIN ANALYZE DELETE FROM t",
            "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x",
            "SELECT * INTO copy FROM t",
            "BEGIN",
            "COMMIT",
            "SET default_transaction_read_only = off",
        ] {
            assert!(ensure_read_only(sql).is_err(), "READ mode allowed: {sql}");
        }
        for sql in [
            "SELECT 1",
            "SELECT * FROM t WHERE a = ANY (ARRAY[1, 2]) ORDER BY b LIMIT 5",
            "WITH x AS (SELECT a, count(*) AS n FROM t GROUP BY a) SELECT * FROM x WHERE n > 1",
            "SELECT a, rank() OVER (PARTITION BY b ORDER BY c) FROM t",
            "SELECT CASE WHEN a THEN (SELECT max(b) FROM u) ELSE 0 END FROM t",
            "SELECT * FROM t, LATERAL (SELECT 1 FROM u WHERE u.id = t.id) s",
            "VALUES (1), (2)",
            "TABLE t",
            "EXPLAIN SELECT * FROM t",
            "EXPLAIN (ANALYZE, FORMAT JSON) SELECT * FROM t",
        ] {
            assert!(ensure_read_only(sql).is_ok(), "READ mode refused: {sql}");
        }
    }

    #[test]
    fn a_refused_statement_names_write_as_the_way_on() {
        for sql in [
            "DELETE FROM t",
            "SELECT pg_sleep(1)",
            "SELECT pg_reload_conf()",
            "SELECT * FROM crosstab('SELECT 1')",
            &format!("SELECT 1{}", " + 1".repeat(500)),
        ] {
            let err = ensure_read_only(sql).unwrap_err();
            assert!(matches!(err, EngineError::ReadOnlyBlocked(_)), "{sql}");
            let text = err.to_string();
            assert!(text.contains("switch to WRITE"), "{text}");
            assert!(!text.contains("every access mode"), "{text}");
        }
        // WRITE would not help with a typing mistake.
        assert!(matches!(
            ensure_read_only("SELEC 1").unwrap_err(),
            EngineError::Policy(_)
        ));
    }

    #[test]
    fn a_very_long_expression_is_handled() {
        let sql = format!("SELECT 1{}", " + 1".repeat(20_000));
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let _ = ensure_read_only(&sql);
                let _ = parsed_root(&sql);
                let _ = split_statements(&sql);
                let _ = crate::edit::editable_source_table(&sql);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn transaction_statements_are_tracked() {
        let effect = |sql: &str| transaction_effect(parsed_root(sql).as_ref());
        assert_eq!(effect("BEGIN"), TxnEffect::Opens);
        assert_eq!(effect("START TRANSACTION"), TxnEffect::Opens);
        assert_eq!(effect("COMMIT"), TxnEffect::Closes);
        assert_eq!(effect("ROLLBACK"), TxnEffect::Closes);
        assert_eq!(effect("COMMIT AND CHAIN"), TxnEffect::Opens);
        assert_eq!(effect("SAVEPOINT a"), TxnEffect::Unchanged);
        assert_eq!(effect("ROLLBACK TO SAVEPOINT a"), TxnEffect::Unchanged);
        assert_eq!(effect("SELECT 1"), TxnEffect::Unchanged);
    }

    #[test]
    fn pooled_describe_only_prepares_plain_selects() {
        let describable = |sql: &str| describable_select(parsed_root(sql).as_ref());
        assert!(describable("SELECT * FROM t"));
        assert!(describable("VALUES (1), (2)"));
        assert!(describable("SELECT a FROM t UNION SELECT b FROM u"));
        assert!(!describable("SELECT * INTO copy FROM t"));
        assert!(!describable("INSERT INTO t VALUES (1) RETURNING *"));
        assert!(!describable("EXPLAIN SELECT 1"));
        assert!(!describable("SHOW search_path"));
    }

    #[test]
    fn pooled_describe_is_one_message_that_cleans_up() {
        let sql = describe_types_sql("nexql_describe_abc", "SELECT 1 -- trailing comment");
        // A trailing line comment must not swallow the rest of the message.
        assert!(sql.contains("SELECT 1 -- trailing comment\n;"));
        assert!(sql.starts_with("PREPARE nexql_describe_abc AS\n"));
        assert!(sql.trim_end().ends_with("DEALLOCATE nexql_describe_abc"));
        // Prepare, read, deallocate: exactly three statements.
        let parsed = pg_query::parse(&sql, 0).expect("describe SQL parses");
        assert_eq!(parsed.protobuf.stmts.len(), 3);
        assert!(!sql.contains("EXECUTE"));
    }

    #[test]
    fn non_transactional_statements_are_detected() {
        let check = |sql: &str| cannot_run_in_transaction(parsed_root(sql).as_ref());
        assert_eq!(check("VACUUM"), Some("VACUUM"));
        assert_eq!(check("VACUUM FULL public.orders"), Some("VACUUM"));
        assert_eq!(check("VACUUM ANALYZE public.orders"), Some("VACUUM"));
        assert_eq!(check("CREATE DATABASE scratch"), Some("CREATE DATABASE"));
        assert_eq!(check("DROP DATABASE scratch"), Some("DROP DATABASE"));
        assert_eq!(
            check("CREATE INDEX CONCURRENTLY idx ON t(a)"),
            Some("CREATE INDEX CONCURRENTLY")
        );
        assert_eq!(
            check("DROP INDEX CONCURRENTLY idx"),
            Some("DROP INDEX CONCURRENTLY")
        );
        assert_eq!(
            check("REINDEX TABLE CONCURRENTLY t"),
            Some("REINDEX CONCURRENTLY")
        );
        assert_eq!(check("REINDEX DATABASE mydb"), Some("REINDEX DATABASE"));
        assert_eq!(check("CLUSTER"), Some("CLUSTER"));
        assert_eq!(check("DISCARD ALL"), Some("DISCARD"));
        assert_eq!(
            check("ALTER SYSTEM SET work_mem = '64MB'"),
            Some("ALTER SYSTEM")
        );

        // Statements that CAN run in a transaction:
        assert_eq!(check("ANALYZE public.orders"), None);
        assert_eq!(check("CREATE INDEX idx ON t(a)"), None);
        assert_eq!(check("DROP INDEX idx"), None);
        assert_eq!(check("REINDEX TABLE t"), None);
        assert_eq!(check("CLUSTER public.orders USING idx"), None);
        assert_eq!(check("SELECT 1"), None);
        assert_eq!(check("INSERT INTO t VALUES (1)"), None);
    }

    #[test]
    fn maintenance_statements_bypass_timeout() {
        let bypass = |sql: &str| is_long_running_maintenance(parsed_root(sql).as_ref());
        assert!(bypass("VACUUM public.t"));
        assert!(bypass("ANALYZE public.t"));
        assert!(bypass("REINDEX TABLE public.t"));
        assert!(bypass("CLUSTER public.t"));
        assert!(bypass("COPY public.t TO STDOUT"));
        assert!(!bypass("SELECT * FROM public.t"));
        assert!(!bypass("UPDATE public.t SET a = 1"));
    }

    #[test]
    fn a_fetch_names_its_statement_in_one_comment() {
        for sql in [
            "SELECT 1",
            "SELECT 1 -- note",
            "SELECT /* a /* b */ c */ 1",
            "SELECT '*/ DROP TABLE t; /*'",
            "SELECT 2 **/*/ 1",
            "SELECT 1 /**//*/**/*/",
            "SELECT 1 *",
        ] {
            let fetch = cursor_fetch_sql("nexql_lim_1", 11, sql);
            let (comment, rest) = fetch.split_once("*/").unwrap();
            assert_eq!(rest, " FETCH 11 FROM nexql_lim_1", "{sql}");
            assert_eq!(comment.matches("/*").count(), 1, "{sql}");
        }
    }

    #[test]
    fn cursor_declare_handles_semicolons_and_comments() {
        let sql = cursor_declare_sql("nexql_lim_1", "SELECT 1 -- note");
        assert!(sql.starts_with("DECLARE nexql_lim_1 CURSOR FOR\nSELECT 1 -- note\n"));
        assert!(pg_query::parse(&sql, 0).is_ok());

        let sql = cursor_declare_sql("nexql_lim_2", "SELECT * FROM t;");
        assert!(sql.contains("SELECT * FROM t\n"));
        assert!(!sql.contains(';'));
        assert!(pg_query::parse(&sql, 0).is_ok());
    }

    #[test]
    fn default_keepalives_respect_explicit_config() {
        let mut cfg = Config::new();
        apply_default_keepalives(&mut cfg);
        assert!(cfg.get_keepalives());
        assert_eq!(cfg.get_keepalives_idle(), Duration::from_secs(30));
        assert_eq!(cfg.get_keepalives_interval(), Some(Duration::from_secs(10)));
        assert_eq!(cfg.get_keepalives_retries(), Some(3));

        let mut custom = Config::new();
        custom.keepalives_idle(Duration::from_secs(90));
        custom.keepalives_interval(Duration::from_secs(15));
        custom.keepalives_retries(5);
        apply_default_keepalives(&mut custom);
        assert_eq!(custom.get_keepalives_idle(), Duration::from_secs(90));
        assert_eq!(
            custom.get_keepalives_interval(),
            Some(Duration::from_secs(15))
        );
        assert_eq!(custom.get_keepalives_retries(), Some(5));

        let mut disabled = Config::new();
        disabled.keepalives(false);
        apply_default_keepalives(&mut disabled);
        assert!(!disabled.get_keepalives());
        assert_eq!(disabled.get_keepalives_interval(), None);
    }

    #[test]
    fn tablespace_ddl_cannot_run_in_a_transaction() {
        let check = |sql: &str| cannot_run_in_transaction(parsed_root(sql).as_ref());
        assert_eq!(
            check("CREATE TABLESPACE fast LOCATION '/ssd'"),
            Some("CREATE TABLESPACE")
        );
        assert_eq!(check("DROP TABLESPACE fast"), Some("DROP TABLESPACE"));
    }

    #[test]
    fn a_newer_server_may_know_syntax_the_parser_does_not() {
        assert_eq!(major_version("17.2"), Some(17));
        assert_eq!(major_version("19beta1 (Debian 19~beta1-1)"), Some(19));
        assert_eq!(major_version("devel"), None);

        let sql = "SELECT * FROM t FROBNICATE x y";
        for known in [None, Some(15), Some(PARSER_MAJOR)] {
            assert!(
                matches!(ensure_read_only_on(sql, known), Err(EngineError::Policy(_))),
                "{known:?}"
            );
        }
        let Err(EngineError::ReadOnlyBlocked(why)) =
            ensure_read_only_on(sql, Some(PARSER_MAJOR + 1))
        else {
            panic!("a newer server is not told about");
        };
        assert!(
            why.contains("newer syntax") && why.contains("syntax error"),
            "{why}"
        );
        // What parses keeps its own reason, and reading keeps working.
        let why = ensure_read_only_on("DELETE FROM t", Some(19)).unwrap_err();
        assert!(why.to_string().contains("can change data"), "{why}");
        ensure_read_only_on("SELECT 1", Some(19)).unwrap();
    }

    #[test]
    fn show_and_postgres_18_syntax_run_in_read_mode() {
        for sql in ["SHOW work_mem", "SHOW ALL", "SELECT 1", "EXPLAIN SELECT 1"] {
            ensure_read_only(sql).unwrap();
        }
        for sql in [
            "SET work_mem = '1MB'",
            "RESET work_mem",
            "UPDATE t SET a = 1 RETURNING WITH (OLD AS o) o.a",
        ] {
            assert!(
                matches!(ensure_read_only(sql), Err(EngineError::ReadOnlyBlocked(_))),
                "{sql}"
            );
        }
    }

    #[tokio::test]
    async fn cancelling_an_unknown_query_does_nothing() {
        let registry = ActiveQueryRegistry::default();
        assert!(!registry.cancel(Uuid::new_v4()).await.unwrap());
    }

    /// A session on `NEXQL_TEST_PG_URL`, or `None` (the test is skipped).
    async fn live(mode: PoolerMode) -> Option<PinnedSession> {
        let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
            eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
            return None;
        };
        let params = nexql_conn::params_from_url(&url).expect("valid test url");
        let params = ConnectionParams {
            url: Some(url),
            ..params
        };
        Some(
            PinnedSession::connect(params, mode, ActiveQueryRegistry::default())
                .await
                .expect("connect to test database"),
        )
    }

    /// Runs a script and drops its events.
    async fn exec_with(
        s: &PinnedSession,
        sql: &str,
        mode: AccessMode,
        options: ScriptOptions,
    ) -> Result<(), EngineError> {
        let (tx, mut rx) = mpsc::channel(64);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let result = s
            .execute_script_with_options(Uuid::new_v4(), sql, mode, options, tx)
            .await;
        let _ = drain.await;
        result
    }

    async fn exec(s: &PinnedSession, sql: &str, mode: AccessMode) -> Result<(), EngineError> {
        exec_with(s, sql, mode, ScriptOptions::default()).await
    }

    #[tokio::test]
    async fn rows_past_the_limit_are_dropped_without_stopping_the_statement() {
        let Some(s) = live(PoolerMode::Session).await else {
            return;
        };
        let schema = format!("cov_rows_{}", Uuid::new_v4().simple());
        exec(&s, &format!("CREATE SCHEMA {schema}"), AccessMode::Write)
            .await
            .unwrap();
        exec(
            &s,
            &format!("CREATE SEQUENCE {schema}.seq"),
            AccessMode::Write,
        )
        .await
        .unwrap();
        let sql = format!("SELECT nextval('{schema}.seq'), g FROM generate_series(1, 20) g");

        let run_capped = |sql: String, stop_early: bool| {
            let s = &s;
            let schema = schema.clone();
            async move {
                let (tx, mut rx) = mpsc::channel(64);
                let collect = async {
                    let mut rows = 0usize;
                    let mut truncated = None;
                    while let Some(event) = rx.recv().await {
                        match event {
                            QueryEvent::Page { page, .. } => rows += page.row_count,
                            QueryEvent::Truncated { limit, .. } => truncated = Some(limit),
                            _ => {}
                        }
                    }
                    (rows, truncated)
                };
                let options = ScriptOptions {
                    max_rows: Some(3),
                    stop_early,
                    ..Default::default()
                };
                let (result, (rows, truncated)) = tokio::join!(
                    s.execute_script_with_options(
                        Uuid::new_v4(),
                        &sql,
                        AccessMode::Write,
                        options,
                        tx,
                    ),
                    collect
                );
                result.unwrap();
                let last = s
                    .query_rows(&format!("SELECT last_value::text FROM {schema}.seq"))
                    .await
                    .unwrap();
                (rows, truncated, last[0][0].clone())
            }
        };

        // The statement runs to its end, so every row's side effect happens,
        // but only the first three rows are kept and Truncated still arrives.
        let (rows, truncated, last) = run_capped(sql.clone(), false).await;
        assert_eq!((rows, truncated, last.as_deref()), (3, Some(3), Some("20")));

        // Stopping early uses a cursor: the server evaluates only limit + 1 rows.
        let (rows, truncated, last) = run_capped(sql.clone(), true).await;
        assert_eq!((rows, truncated, last.as_deref()), (3, Some(3), Some("24")));

        exec(
            &s,
            &format!("DROP SCHEMA {schema} CASCADE"),
            AccessMode::Write,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn copy_moves_rows_in_and_out_and_respects_transactions() {
        let Some(s) = live(PoolerMode::Session).await else {
            return;
        };
        let t = format!("cov_sess_copy_{}", Uuid::new_v4().simple());
        exec(
            &s,
            &format!("CREATE TABLE {t} (id int, name text)"),
            AccessMode::Write,
        )
        .await
        .unwrap();

        let mut input: &[u8] = b"1\talpha\n2\tbeta\n";
        let loaded = s
            .copy_in_bytes(&format!("COPY {t} FROM STDIN"), &mut input)
            .await
            .unwrap();
        assert_eq!(loaded, 2);

        let mut out = Vec::new();
        let bytes = s
            .copy_out_bytes(&format!("COPY {t} TO STDOUT"), &mut out)
            .await
            .unwrap();
        assert_eq!(out, b"1\talpha\n2\tbeta\n");
        assert_eq!(bytes, out.len() as u64);

        // Read-only copy-out streams the same bytes and leaves no transaction open.
        let (tx, mut rx) = mpsc::channel(16);
        s.copy_out_read_only(
            Uuid::new_v4(),
            "SET LOCAL work_mem = '4MB'",
            &format!("COPY {t} TO STDOUT"),
            &tx,
        )
        .await
        .unwrap();
        drop(tx);
        let mut streamed = Vec::new();
        while let Some(chunk) = rx.recv().await {
            if let CopyChunk::Data(b) = chunk {
                streamed.extend_from_slice(&b);
            }
        }
        assert_eq!(streamed, out);
        assert!(!s.in_transaction());

        // A consumer that stops listening ends the copy with an error.
        let (gone_tx, gone_rx) = mpsc::channel(1);
        drop(gone_rx);
        let err = s
            .copy_out_read_only(
                Uuid::new_v4(),
                "SET LOCAL work_mem = '4MB'",
                &format!("COPY {t} TO STDOUT"),
                &gone_tx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Unsupported(_)), "{err}");

        // COPY in its own transaction, after a statement that is part of it.
        let committing = AtomicBool::new(false);
        let mut more: &[u8] = b"3\tgamma\n";
        let rows = s
            .copy_in_transaction(
                Uuid::new_v4(),
                &[format!("DELETE FROM {t} WHERE id = 1")],
                &format!("COPY {t} FROM STDIN"),
                &mut more,
                &committing,
            )
            .await
            .unwrap();
        assert_eq!(rows, 1);
        assert!(committing.load(Ordering::SeqCst));
        assert!(!s.in_transaction());
        let count = s
            .query_rows(&format!("SELECT count(*)::text FROM {t}"))
            .await
            .unwrap();
        assert_eq!(count[0][0].as_deref(), Some("2"));

        // A COPY that fails is rolled back, so nothing from it lands.
        let committing = AtomicBool::new(false);
        let mut bad: &[u8] = b"not-a-number\tdelta\n";
        let failed = s
            .copy_in_transaction(
                Uuid::new_v4(),
                &[],
                &format!("COPY {t} FROM STDIN"),
                &mut bad,
                &committing,
            )
            .await;
        assert!(failed.is_err());
        assert!(!committing.load(Ordering::SeqCst));
        assert!(!s.in_transaction());
        let count = s
            .query_rows(&format!("SELECT count(*)::text FROM {t}"))
            .await
            .unwrap();
        assert_eq!(count[0][0].as_deref(), Some("2"));

        exec(&s, &format!("DROP TABLE {t}"), AccessMode::Write)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn open_transactions_block_side_channels_and_failures_abort_them() {
        let Some(s) = live(PoolerMode::Session).await else {
            return;
        };
        // A script that opens a transaction and then fails is rolled back, so
        // open the transaction first and fail inside it in a later run.
        exec(&s, "BEGIN; SELECT 1/0", AccessMode::Write)
            .await
            .unwrap_err();
        assert!(!s.in_transaction(), "a failed script undoes its own BEGIN");
        exec(&s, "BEGIN", AccessMode::Write).await.unwrap();
        exec(&s, "SELECT 1/0", AccessMode::Write).await.unwrap_err();
        assert!(s.in_transaction());
        assert!(s.tx_aborted(), "an error inside a transaction aborts it");

        assert!(matches!(
            s.query_rows("SELECT 1").await,
            Err(EngineError::TransactionOpen)
        ));
        assert!(matches!(
            s.apply_edits(&["SELECT 1".to_string()]).await,
            Err(EngineError::TransactionOpen)
        ));
        let (tx, _rx) = mpsc::channel(1);
        assert!(matches!(
            s.copy_out_read_only(Uuid::new_v4(), "", "COPY (SELECT 1) TO STDOUT", &tx)
                .await,
            Err(EngineError::TransactionOpen)
        ));

        exec(&s, "ROLLBACK", AccessMode::Write).await.unwrap();
        assert!(!s.in_transaction());
        assert!(!s.tx_aborted());

        // Manual commit keeps writes in a transaction until the user decides.
        let manual = ScriptOptions {
            commit_mode: CommitMode::Manual,
            ..Default::default()
        };
        exec_with(&s, "SELECT 1 AS manual_probe", AccessMode::Write, manual)
            .await
            .unwrap();
        // Like psql with AUTOCOMMIT off: every statement opens the
        // transaction, reads included.
        assert!(s.in_transaction(), "manual commit opens a transaction");
        exec(&s, "ROLLBACK", AccessMode::Write).await.unwrap();
        assert!(!s.in_transaction());
        exec_with(
            &s,
            "CREATE TEMP TABLE cov_sess_manual (a int)",
            AccessMode::Write,
            manual,
        )
        .await
        .unwrap();
        assert!(s.in_transaction());
        exec(&s, "ROLLBACK", AccessMode::Write).await.unwrap();
        assert!(!s.in_transaction());
    }

    #[tokio::test]
    async fn maintenance_skips_the_timeout_and_pooled_sessions_set_it_locally() {
        let Some(s) = live(PoolerMode::Session).await else {
            return;
        };
        s.apply_statement_timeout(60_000).await.unwrap();
        let bypass = ScriptOptions {
            bypass_timeout: true,
            ..Default::default()
        };
        exec_with(&s, "VACUUM", AccessMode::Write, bypass)
            .await
            .unwrap();
        assert_eq!(s.statement_timeout_ms(), 60_000);
        let shown = s.query_rows("SHOW statement_timeout").await.unwrap();
        assert_eq!(shown[0][0].as_deref(), Some("1min"), "timeout restored");

        let Some(pooled) = live(PoolerMode::Transaction).await else {
            return;
        };
        pooled.apply_statement_timeout(30_000).await.unwrap();
        let rows = pooled.query_rows("SELECT 7::text").await.unwrap();
        assert_eq!(rows[0][0].as_deref(), Some("7"));
    }

    #[tokio::test]
    async fn transaction_pooler_refuses_listen_and_sessions_receive_notifications() {
        let Some(pooled) = live(PoolerMode::Transaction).await else {
            return;
        };
        let err = exec(&pooled, "LISTEN cov_sess_pooled", AccessMode::Write)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("LISTEN"), "{err}");

        let Some(s) = live(PoolerMode::Session).await else {
            return;
        };
        let channel = format!("cov_sess_{}", Uuid::new_v4().simple());
        let mut events = s.subscribe_events();
        exec(&s, &format!("LISTEN {channel}"), AccessMode::Write)
            .await
            .unwrap();
        exec(&s, &format!("NOTIFY {channel}, 'hello'"), AccessMode::Write)
            .await
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(ServerEvent::Notification {
                    channel,
                    payload,
                    process_id,
                }) = events.recv().await
                {
                    return (channel, payload, process_id);
                }
            }
        })
        .await
        .expect("notification arrives");
        assert_eq!(received.0, channel);
        assert_eq!(received.1, "hello");
        assert!(received.2 > 0);
    }
}
