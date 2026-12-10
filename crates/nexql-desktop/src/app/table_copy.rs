//! Whole-table CSV export and import over `COPY`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{Context, PathPromptOptions, Window};
use nexql_desktop_engine::{DbObject, PinnedSession, quote_ident};
use nexql_policy::AccessMode;
use tokio::io::{AsyncBufReadExt as _, BufReader};

use super::query::audit;
use super::{NexqlDesktopApp, UiEvent};

/// Streams a table into a new CSV file. The data can be sensitive, so the file
/// is private from the first byte, and a failed export leaves nothing behind.
async fn export(session: &PinnedSession, sql: &str, path: &Path) -> Result<u64, String> {
    let part = path.with_extension("nexql-part");
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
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

/// The column names on the first line of a CSV file.
fn parse_header(line: &str) -> Option<Vec<String>> {
    let line = line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n']);
    let mut names = vec![String::new()];
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                names.last_mut()?.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => names.push(String::new()),
            c => names.last_mut()?.push(c),
        }
    }
    (!quoted && names.iter().all(|n| !n.is_empty())).then_some(names)
}

/// `COPY ... FROM STDIN` naming the columns in the file's own order, so a
/// reordered file cannot put values in the wrong columns.
async fn import_statement(table: &str, path: &Path) -> Result<String, String> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    let mut line = String::new();
    BufReader::new(file)
        .read_line(&mut line)
        .await
        .map_err(|e| e.to_string())?;
    let columns = parse_header(&line).ok_or("the first line must list the column names")?;
    let columns: Vec<String> = columns.iter().map(|c| quote_ident(c)).collect();
    Ok(format!(
        "COPY {table} ({}) FROM STDIN WITH (FORMAT csv, HEADER true)",
        columns.join(", ")
    ))
}

impl NexqlDesktopApp {
    fn session_for_copy(&mut self, cx: &mut Context<Self>) -> Option<Arc<PinnedSession>> {
        if self.running.is_some() || self.committing {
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = self.env.data_dir.join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let picked = cx.prompt_for_new_path(&dir, Some(&format!("{}.csv", object.name)));
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update_in(cx, |app, _, cx| match picked {
                Ok(Ok(Some(path))) => app.export_table(&object, path, cx),
                Ok(Err(err)) => app.warn(format!("The file picker failed: {err}"), cx),
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn choose_import_file(
        &mut self,
        object: DbObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.access_mode == AccessMode::Read {
            self.warn("Switch from READ to WRITE before importing.", cx);
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update_in(cx, |app, _, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        app.import_table(&object, path, cx);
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
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_for_copy(cx) else {
            return;
        };
        let table = object.qualified_name();
        let sql = format!("COPY (SELECT * FROM {table}) TO STDOUT WITH (FORMAT csv, HEADER true)");
        let profile = self.active_profile.clone().unwrap_or_default();
        let (database, mode) = (self.database_name(), self.access_mode);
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

    /// Appends a CSV file to a table. `COPY` is atomic: one bad row and
    /// nothing is added.
    pub(super) fn import_table(
        &mut self,
        object: &DbObject,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.access_mode == AccessMode::Read {
            self.warn("Switch from READ to WRITE before importing.", cx);
            return;
        }
        let Some(session) = self.session_for_copy(cx) else {
            return;
        };
        let table = object.qualified_name();
        let profile = self.active_profile.clone().unwrap_or_default();
        let (database, mode) = (self.database_name(), self.access_mode);
        let (events, store) = (self.events.clone(), Arc::clone(&self.env.state_store));
        self.log(format!("Importing into {table}..."));
        self.env.runtime.spawn(async move {
            let outcome = async {
                let sql = import_statement(&table, &path).await?;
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

#[cfg(test)]
mod tests {
    use super::parse_header;

    #[test]
    fn csv_headers_keep_quoted_commas_and_quotes() {
        assert_eq!(
            parse_header("\u{feff}id,\"last, first\",\"say \"\"hi\"\"\"\r\n").unwrap(),
            ["id", "last, first", "say \"hi\""]
        );
        assert_eq!(parse_header("id,,name"), None);
        assert_eq!(parse_header("\"open"), None);
        assert_eq!(parse_header(""), None);
    }
}
