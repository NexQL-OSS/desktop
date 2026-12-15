use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, pin_mut};
use nexql_conn::ConnectionParams;
use nexql_conn::tls::{build_rustls_connector, connection_needs_tls, pg_config_from_params};
use nexql_policy::{AccessMode, SqlDecision, validate_readonly_sql};
use pg_query::protobuf::TransactionStmtKind;
use pg_query::protobuf::node::Node as NodeEnum;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_postgres::{
    AsyncMessage, CancelToken, Client, Config, Connection, NoTls, SimpleQueryMessage, Socket,
};
use uuid::Uuid;

use crate::columnar::{ColumnSchema, PAGE_SIZE, ResultPage};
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
    CommandComplete {
        index: usize,
        rows_affected: u64,
    },
    Finished,
}

/// Registry tracking active `CancelToken`s by query ID for out-of-band cancellation.
#[derive(Clone, Default)]
pub struct ActiveQueryRegistry {
    tokens: Arc<Mutex<HashMap<Uuid, (CancelToken, ConnectionParams)>>>,
}

impl ActiveQueryRegistry {
    pub fn register(&self, id: Uuid, token: CancelToken, params: ConnectionParams) {
        if let Ok(mut guard) = self.tokens.lock() {
            guard.insert(id, (token, params));
        }
    }

    pub fn unregister(&self, id: Uuid) {
        if let Ok(mut guard) = self.tokens.lock() {
            guard.remove(&id);
        }
    }

    /// Cancels an active query over an out-of-band PostgreSQL cancel socket.
    pub async fn cancel(&self, id: Uuid) -> Result<bool, EngineError> {
        let entry = {
            let guard = self
                .tokens
                .lock()
                .map_err(|_| EngineError::Postgres("query registry lock poisoned".into()))?;
            guard.get(&id).cloned()
        };
        let Some((token, params)) = entry else {
            return Ok(false);
        };
        if connection_needs_tls(&params) {
            let tls = build_rustls_connector(&params)?;
            token.cancel_query(tls).await?;
        } else {
            token.cancel_query(NoTls).await?;
        }
        Ok(true)
    }
}

/// Rejects any statement that is not allowed while the session is in READ mode.
pub fn ensure_read_only(sql: &str) -> Result<(), EngineError> {
    match validate_readonly_sql(sql)? {
        SqlDecision::Allow => Ok(()),
        SqlDecision::Reject => {
            let first_line = sql.trim().lines().next().unwrap_or_default();
            let preview: String = first_line.chars().take(80).collect();
            Err(EngineError::ReadOnlyBlocked(format!(
                "`{preview}` can change data or server state. Only plain SELECT and EXPLAIN run in \
                 READ mode"
            )))
        }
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
    let parsed = pg_query::parse(sql).ok()?;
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
/// before PostgreSQL 14 (no `result_types` column) return no rows instead of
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
    params: ConnectionParams,
    client: Client,
    capabilities: PoolerCapabilities,
    events_tx: broadcast::Sender<ServerEvent>,
    driver_task: JoinHandle<()>,
    registry: ActiveQueryRegistry,
    /// Serializes work so READ-mode wrapper transactions never interleave.
    run_lock: tokio::sync::Mutex<()>,
    in_transaction: AtomicBool,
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
                    break;
                }
            }
        }
    })
}

async fn open_client(
    pg_cfg: Config,
    params: &ConnectionParams,
    events_tx: &broadcast::Sender<ServerEvent>,
) -> Result<(Client, JoinHandle<()>), EngineError> {
    if connection_needs_tls(params) {
        let tls = build_rustls_connector(params)?;
        let (client, conn) = pg_cfg.connect(tls).await?;
        return Ok((client, spawn_driver::<Socket, _>(conn, events_tx.clone())));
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
        return Ok((client, spawn_driver::<Socket, _>(conn, events_tx.clone())));
    }

    // `prefer` / `allow` / unset: attempt TLS first (matching libpq `prefer`)
    // and fall back to plaintext if the server refuses SSL negotiation.
    let mut tls_params = params.clone();
    tls_params.sslmode = Some("require".to_string());
    if let Ok(tls) = build_rustls_connector(&tls_params) {
        match pg_cfg.clone().connect(tls).await {
            Ok((client, conn)) => {
                return Ok((client, spawn_driver::<Socket, _>(conn, events_tx.clone())));
            }
            Err(err) if err.as_db_error().is_some() => return Err(err.into()),
            Err(_) => {}
        }
    }
    let (client, conn) = pg_cfg.connect(NoTls).await?;
    Ok((client, spawn_driver::<Socket, _>(conn, events_tx.clone())))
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
        pg_cfg.connect_timeout(std::time::Duration::from_secs(20));

        let (events_tx, _) = broadcast::channel(128);
        let (client, driver_task) = open_client(pg_cfg, &effective, &events_tx).await?;

        Ok(Self {
            params: effective,
            client,
            capabilities,
            events_tx,
            driver_task,
            registry,
            run_lock: tokio::sync::Mutex::new(()),
            in_transaction: AtomicBool::new(false),
            _tunnel: tunnel,
        })
    }

    /// Connection parameters as dialled. Behind an SSH tunnel the port is the
    /// local forwarder's.
    pub fn params(&self) -> &ConnectionParams {
        &self.params
    }

    /// Sets `statement_timeout` (in milliseconds; `0` disables) on this session.
    pub async fn apply_statement_timeout(&self, timeout_ms: u32) -> Result<(), EngineError> {
        let _guard = self.run_lock.lock().await;
        self.client
            .batch_execute(&format!("SET statement_timeout = {timeout_ms}"))
            .await?;
        Ok(())
    }

    pub fn is_tunneled(&self) -> bool {
        self._tunnel.is_some()
    }

    pub fn capabilities(&self) -> PoolerCapabilities {
        self.capabilities
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<ServerEvent> {
        self.events_tx.subscribe()
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.client.cancel_token()
    }

    /// True while a transaction opened by the user's own SQL is still open.
    pub fn in_transaction(&self) -> bool {
        self.in_transaction.load(Ordering::SeqCst)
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
        let statements = split_statements(script)?;
        if access_mode == AccessMode::Read {
            for stmt in &statements {
                ensure_read_only(&stmt.sql)?;
            }
        }

        let _guard = self.run_lock.lock().await;
        if access_mode == AccessMode::Read && self.in_transaction() {
            return Err(EngineError::TransactionOpen);
        }

        self.registry
            .register(query_id, self.client.cancel_token(), self.params.clone());
        let was_in_transaction = self.in_transaction();

        let mut result = Ok(());
        for stmt in &statements {
            result = if access_mode == AccessMode::Read {
                self.run_read_only(stmt, &tx).await
            } else {
                self.run_tracked(stmt, &tx).await
            };
            if result.is_err() {
                break;
            }
        }

        // A script that opened a transaction and then failed must not leave
        // the connection stuck in "current transaction is aborted".
        if result.is_err() && !was_in_transaction && self.in_transaction() {
            let _ = self.client.batch_execute("ROLLBACK").await;
            self.in_transaction.store(false, Ordering::SeqCst);
        }

        self.registry.unregister(query_id);
        result?;
        let _ = tx.send(QueryEvent::Finished).await;
        Ok(())
    }

    async fn run_read_only(
        &self,
        stmt: &SqlStatement,
        tx: &mpsc::Sender<QueryEvent>,
    ) -> Result<(), EngineError> {
        self.client
            .batch_execute("BEGIN TRANSACTION READ ONLY")
            .await?;
        let result = self.run_statement(stmt, parsed_root(&stmt.sql), tx).await;
        let ended = self.client.batch_execute("ROLLBACK").await;
        result?;
        ended?;
        Ok(())
    }

    async fn run_tracked(
        &self,
        stmt: &SqlStatement,
        tx: &mpsc::Sender<QueryEvent>,
    ) -> Result<(), EngineError> {
        let root = parsed_root(&stmt.sql);
        if !self.capabilities.supports_listen && matches!(root, Some(NodeEnum::ListenStmt(_))) {
            return Err(EngineError::Unsupported(
                "LISTEN does not work through a transaction pooler".into(),
            ));
        }
        let effect = transaction_effect(root.as_ref());
        let result = self.run_statement(stmt, root, tx).await;
        match effect {
            TxnEffect::Opens if result.is_ok() => {
                self.in_transaction.store(true, Ordering::SeqCst);
            }
            // COMMIT / ROLLBACK end the transaction even when they report an error.
            TxnEffect::Closes => self.in_transaction.store(false, Ordering::SeqCst),
            _ => {}
        }
        result
    }

    async fn run_statement(
        &self,
        stmt: &SqlStatement,
        root: Option<NodeEnum>,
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

        let stream = self.client.simple_query_raw(&stmt.sql).await?;
        pin_mut!(stream);

        let mut schema: Vec<ColumnSchema> = Vec::new();
        let mut rows: Vec<Vec<Option<String>>> = Vec::new();
        let mut page_index = 0usize;
        let mut affected = 0u64;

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
                    let mut values = Vec::with_capacity(row.len());
                    for i in 0..row.len() {
                        values.push(row.try_get(i)?.map(str::to_string));
                    }
                    rows.push(values);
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
        if !rows.is_empty() {
            let page = ResultPage::from_text_rows(page_index, &schema, rows);
            let _ = tx
                .send(QueryEvent::Page {
                    index: stmt.index,
                    page,
                })
                .await;
        }
        let _ = tx
            .send(QueryEvent::CommandComplete {
                index: stmt.index,
                rows_affected: affected,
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
        let result = self.client.simple_query(sql).await;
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
    pub async fn copy_out_bytes(
        &self,
        copy_sql: &str,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> Result<u64, EngineError> {
        use tokio::io::AsyncWriteExt;
        let _guard = self.run_lock.lock().await;
        let stream = self.client.copy_out(copy_sql).await?;
        pin_mut!(stream);
        let mut total = 0u64;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            total += bytes.len() as u64;
            writer.write_all(&bytes).await?;
        }
        writer.flush().await?;
        Ok(total)
    }

    /// Streams `COPY ... FROM STDIN` bytes from `reader`.
    pub async fn copy_in_bytes(
        &self,
        copy_sql: &str,
        reader: &mut (impl tokio::io::AsyncRead + Unpin),
    ) -> Result<u64, EngineError> {
        use tokio::io::AsyncReadExt;
        let _guard = self.run_lock.lock().await;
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
        assert!(ensure_read_only("SELECT 1").is_ok());
        assert!(ensure_read_only("EXPLAIN SELECT * FROM t").is_ok());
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
        let parsed = pg_query::parse(&sql).expect("describe SQL parses");
        assert_eq!(parsed.protobuf.stmts.len(), 3);
        assert!(!sql.contains("EXECUTE"));
    }
}
