//! Table export and import over `COPY`, with the options the import and
//! export dialog picked.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{Context, PathPromptOptions, Window};
use nexql_desktop_engine::{DbObject, PinnedSession};
use nexql_policy::AccessMode;
use tokio::io::{AsyncBufReadExt as _, BufReader};

use super::query::audit;
use super::{NexqlDesktopApp, UiEvent};
use crate::copy_options::{self, CopyOptions};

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
        if self.ws.running.is_some() || self.ws.committing {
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
        self.log(format!("Exporting {table}..."));
        self.env.runtime.spawn(async move {
            let mut message = match export(&session, &sql, &path).await {
                Ok(_) => format!("Exported {table} to {}", path.display()),
                Err(why) => format!("Export of {table} failed: {why}"),
            };
            if let Err(why) = audit(&store, &profile, &database, mode, "export_csv", &sql) {
                message.push_str(&format!(" (audit log failed: {why})"));
            }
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
