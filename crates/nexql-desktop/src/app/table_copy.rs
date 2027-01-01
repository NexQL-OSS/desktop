//! Table export and import over `COPY`, with the options the import and
//! export dialog picked.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{Context, PathPromptOptions, Window};
use nexql_desktop_engine::{CopyChunk, CopyReader, DbObject, PinnedSession, QueryEvent};
use nexql_policy::AccessMode;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::query::audit;
use super::{NexqlDesktopApp, UiEvent};
use crate::copy_options::{self, CopyFormat, CopyOptions};
use crate::file_import::{self, ColumnMapping, StructuredFormat};
use crate::row_export::{self, RowExportOptions, RowFormat};
use crate::xlsx_export::{self, SheetItem};

/// Streams a table into a new CSV file. The data can be sensitive, so the file
/// is private from the first byte, and a failed export leaves nothing behind.
async fn export(session: &PinnedSession, sql: &str, path: &Path) -> Result<u64, String> {
    let part = path.with_extension("nexql-part");
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&part)
        .await
        .map_err(|e| format!("could not create {}: {e}", part.display()))?;
    let written = match session.copy_out_bytes(sql, &mut file).await {
        Ok(bytes) => tokio::fs::rename(&part, path)
            .await
            .map(|()| bytes)
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if written.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    written
}

/// Streams a `SELECT` query into a new `.xlsx` file with bounded memory.
async fn export_table_xlsx(
    session: &PinnedSession,
    sql: &str,
    path: &Path,
    sheet_name: &str,
) -> Result<u64, String> {
    let path_owned = path.to_path_buf();
    let sheet_owned = sheet_name.to_string();
    export_table_streamed(session, sql, move |next| {
        xlsx_export::write_file(&path_owned, &sheet_owned, next)
    })
    .await
}

/// Streams a `SELECT` query into a new SQL INSERT, Markdown or HTML file.
async fn export_table_rows(
    session: &PinnedSession,
    sql: &str,
    path: &Path,
    format: RowFormat,
    table: &str,
) -> Result<u64, String> {
    let path_owned = path.to_path_buf();
    let table = table.to_string();
    export_table_streamed(session, sql, move |next| {
        row_export::write_file(
            &path_owned,
            format,
            &RowExportOptions::default(),
            &table,
            next,
        )
    })
    .await
}

/// Runs `sql` and hands its columns and rows, page by page, to `write` on a
/// blocking thread, so memory stays bounded however large the table.
async fn export_table_streamed(
    session: &PinnedSession,
    sql: &str,
    write: impl FnOnce(&mut dyn FnMut() -> Option<SheetItem>) -> Result<u64, String> + Send + 'static,
) -> Result<u64, String> {
    let (item_tx, item_rx) = std::sync::mpsc::sync_channel::<SheetItem>(4);
    let writer = tokio::task::spawn_blocking(move || write(&mut || item_rx.recv().ok()));

    let (qtx, mut qrx) = mpsc::channel::<QueryEvent>(8);
    let forward = tokio::spawn(async move {
        let mut col_count = 0usize;
        while let Some(event) = qrx.recv().await {
            match event {
                QueryEvent::Columns { schema, .. } => {
                    col_count = schema.len();
                    if item_tx.send(SheetItem::Columns(schema)).is_err() {
                        return;
                    }
                }
                QueryEvent::Page { page, .. } => {
                    let mut rows = Vec::with_capacity(page.row_count);
                    for r in 0..page.row_count {
                        let vals: Vec<Option<String>> = (0..col_count)
                            .map(|c| page.text_at(r, c).flatten())
                            .collect();
                        rows.push(vals);
                    }
                    if item_tx.send(SheetItem::Rows(rows)).is_err() {
                        return;
                    }
                }
                _ => {}
            }
        }
        let _ = item_tx.send(SheetItem::End);
    });

    let query_res = session
        .execute_script(Uuid::new_v4(), sql, AccessMode::Read, qtx)
        .await
        .map_err(|e| e.to_string());
    let _ = forward.await;
    let write_res = writer
        .await
        .map_err(|e| format!("Export writer failed: {e}"))?;
    query_res?;
    write_res
}

/// `COPY ... FROM STDIN` for the file at `path`: with a header, the file's
/// own first line names the columns.
async fn import_statement(
    table: &str,
    path: &Path,
    options: &CopyOptions,
) -> Result<String, String> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    let mut line = String::new();
    if options.header {
        BufReader::new(file)
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
    }
    copy_options::import_sql(table, options, options.header.then_some(line.as_str()))
}

impl NexqlDesktopApp {
    fn session_for_copy(&mut self, cx: &mut Context<Self>) -> Option<Arc<PinnedSession>> {
        if self.ws.running.is_some() || self.ws.committing() {
            self.warn("Wait for the running query to finish.", cx);
            return None;
        }
        let session = self.live().map(|l| Arc::clone(&l.session));
        if session.is_none() {
            self.warn("Not connected.", cx);
        }
        session
    }

    pub(super) fn choose_export_file(
        &mut self,
        object: DbObject,
        options: CopyOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = self.env.data_dir.join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let file_name = format!("{}.{}", object.name, options.format.extension());
        let picked = cx.prompt_for_new_path(&dir, Some(&file_name));
        // The file must go to the connection the dialog was about.
        let asked_on = self.ws.id;
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update_in(cx, |app, _, cx| match picked {
                _ if app.ws.id != asked_on => app.warn(
                    "The connection changed while you chose a file. Nothing was done.",
                    cx,
                ),
                Ok(Ok(Some(path))) => app.export_table(&object, path, &options, cx),
                Ok(Err(err)) => app.warn(format!("The file picker failed: {err}"), cx),
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn choose_import_file(
        &mut self,
        object: DbObject,
        options: CopyOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ws.access_mode == AccessMode::Read {
            self.log("Switch from READ to WRITE before importing.");
            self.offer_mode(AccessMode::Write, "Importing needs WRITE mode.", None, cx);
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        // The file must go to the connection the dialog was about.
        let asked_on = self.ws.id;
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update_in(cx, |app, _, cx| match picked {
                _ if app.ws.id != asked_on => app.warn(
                    "The connection changed while you chose a file. Nothing was done.",
                    cx,
                ),
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        app.import_table(&object, path, &options, cx);
                    }
                }
                Ok(Err(err)) => app.warn(format!("The file picker failed: {err}"), cx),
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn export_table(
        &mut self,
        object: &DbObject,
        path: PathBuf,
        options: &CopyOptions,
        cx: &mut Context<Self>,
    ) {
        let table = object.qualified_name();
        let sql = match copy_options::export_sql(&table, options) {
            Ok(sql) => sql,
            Err(why) => {
                self.warn(why, cx);
                return;
            }
        };
        let Some(session) = self.session_for_copy(cx) else {
            return;
        };
        let profile = self.ws.profile.clone().unwrap_or_default();
        let (database, mode) = (self.database_name(), self.ws.access_mode);
        let (events, store) = (self.events.clone(), Arc::clone(&self.env.state_store));
        let is_xlsx = options.format == CopyFormat::Xlsx;
        let row_format = options.format.row_format();
        let sheet_name = object.name.clone();
        self.log(format!("Exporting {table}..."));
        self.env.runtime.spawn(async move {
            let (mut message, action) = if let Some(format) = row_format {
                let res = export_table_rows(&session, &sql, &path, format, &table).await;
                let msg = match res {
                    Ok(rows) => format!("Exported {rows} row(s) of {table} to {}", path.display()),
                    Err(why) => format!("Export of {table} failed: {why}"),
                };
                (msg, format.audit_action())
            } else if is_xlsx {
                let res = export_table_xlsx(&session, &sql, &path, &sheet_name).await;
                let msg = match res {
                    Ok(rows) => format!("Exported {rows} row(s) of {table} to {}", path.display()),
                    Err(why) => format!("Export of {table} failed: {why}"),
                };
                (msg, "export_xlsx")
            } else {
                let msg = match export(&session, &sql, &path).await {
                    Ok(_) => format!("Exported {table} to {}", path.display()),
                    Err(why) => format!("Export of {table} failed: {why}"),
                };
                (msg, "export_csv")
            };
            if let Err(why) = audit(&store, &profile, &database, mode, action, &sql) {
                message.push_str(&format!(" (audit log failed: {why})"));
            }
            let _ = events.send(UiEvent::Copied(message));
        });
        cx.notify();
    }

    /// Imports an `.xlsx` or JSON/NDJSON file into `object` using the user's
    /// column mapping, streaming over `COPY ... FROM STDIN` (all or nothing).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn import_structured_table(
        &mut self,
        object: &DbObject,
        path: PathBuf,
        format: StructuredFormat,
        sheet: Option<String>,
        has_header: bool,
        mappings: Vec<ColumnMapping>,
        cx: &mut Context<Self>,
    ) {
        if self.ws.access_mode == AccessMode::Read {
            self.log("Switch from READ to WRITE before importing.");
            self.offer_mode(AccessMode::Write, "Importing needs WRITE mode.", None, cx);
            return;
        }
        let table = object.qualified_name();
        let copy_sql = match file_import::build_copy_in_sql(&table, &mappings) {
            Ok(sql) => sql,
            Err(why) => {
                self.warn(why, cx);
                return;
            }
        };
        let Some(session) = self.session_for_copy(cx) else {
            return;
        };
        let profile = self.ws.profile.clone().unwrap_or_default();
        let (database, mode) = (self.database_name(), self.ws.access_mode);
        let (events, store) = (self.events.clone(), Arc::clone(&self.env.state_store));
        self.log(format!("Importing {} into {table}...", path.display()));
        self.env.runtime.spawn(async move {
            let outcome = async {
                let (tx, rx) = mpsc::channel::<CopyChunk>(16);
                let mut reader = CopyReader::new(rx);
                let producer = tokio::task::spawn_blocking(move || {
                    file_import::stream_to_copy(
                        &path,
                        format,
                        sheet.as_deref(),
                        has_header,
                        &mappings,
                        &tx,
                    )
                });
                let copy_res = session
                    .copy_in_bytes(&copy_sql, &mut reader)
                    .await
                    .map_err(|e| e.to_string());
                let prod_res = producer
                    .await
                    .map_err(|e| format!("Import worker failed: {e}"))?;
                prod_res?;
                let rows = copy_res?;
                Ok::<_, String>(rows)
            }
            .await;
            let message = match outcome {
                Ok(rows) => {
                    let mut message = format!("Imported {rows} row(s) into {table}");
                    if let Err(why) = audit(
                        &store,
                        &profile,
                        &database,
                        mode,
                        format.audit_action(),
                        &copy_sql,
                    ) {
                        message.push_str(&format!(" (audit log failed: {why})"));
                    }
                    message
                }
                Err(why) => format!("Nothing was imported into {table}: {why}"),
            };
            let _ = events.send(UiEvent::Copied(message));
        });
        cx.notify();
    }

    /// Appends a file to a table. `COPY` is atomic: one bad row and nothing
    /// is added.
    pub(super) fn import_table(
        &mut self,
        object: &DbObject,
        path: PathBuf,
        options: &CopyOptions,
        cx: &mut Context<Self>,
    ) {
        if self.ws.access_mode == AccessMode::Read {
            self.log("Switch from READ to WRITE before importing.");
            self.offer_mode(AccessMode::Write, "Importing needs WRITE mode.", None, cx);
            return;
        }
        let Some(session) = self.session_for_copy(cx) else {
            return;
        };
        let table = object.qualified_name();
        let profile = self.ws.profile.clone().unwrap_or_default();
        let (database, mode) = (self.database_name(), self.ws.access_mode);
        let (events, store) = (self.events.clone(), Arc::clone(&self.env.state_store));
        let options = options.clone();
        self.log(format!("Importing into {table}..."));
        self.env.runtime.spawn(async move {
            let outcome = async {
                let sql = import_statement(&table, &path, &options).await?;
                let mut file = tokio::fs::File::open(&path)
                    .await
                    .map_err(|e| e.to_string())?;
                let rows = session
                    .copy_in_bytes(&sql, &mut file)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>((rows, sql))
            }
            .await;
            let message = match outcome {
                Ok((rows, sql)) => {
                    let mut message = format!("Imported {rows} row(s) into {table}");
                    if let Err(why) = audit(&store, &profile, &database, mode, "import_csv", &sql) {
                        message.push_str(&format!(" (audit log failed: {why})"));
                    }
                    message
                }
                Err(why) => format!("Nothing was imported into {table}: {why}"),
            };
            let _ = events.send(UiEvent::Copied(message));
        });
        cx.notify();
    }
}
