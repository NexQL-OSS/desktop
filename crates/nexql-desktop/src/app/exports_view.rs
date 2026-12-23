//! The Exports tab of the results panel: lists, previews and manages files
//! saved under `<data_dir>/exports/`.

use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};

use super::ui::{Btn, TextScale as _};
use super::{NexqlDesktopApp, RailSection, ResultTab};
use crate::access::{Control as _, FollowsFocus as _, Role};
use crate::kit::zpx;

/// Most of a text export shown in the preview pane.
pub(super) const PREVIEW_LIMIT: usize = 256 * 1024;
/// Largest text export copied whole to the clipboard.
const COPY_LIMIT: u64 = 16 * 1024 * 1024;

const TEXT_EXTENSIONS: &[&str] = &[
    "csv", "tsv", "json", "sql", "md", "markdown", "html", "htm", "txt", "svg", "xml", "log",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ExportEntry {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub badge: String,
    pub text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExportPreview {
    Text {
        text: String,
        truncated: bool,
        total: u64,
    },
    Binary {
        badge: String,
        size: u64,
    },
    Error(String),
}

#[derive(Default)]
pub(super) struct ExportsUi {
    pub files: Vec<ExportEntry>,
    pub selected: Option<String>,
    pub preview: Option<ExportPreview>,
}

impl ExportsUi {
    pub(super) fn refresh(&mut self, data_dir: &Path) {
        self.files = scan_exports(data_dir);
        let Some(name) = self.selected.clone() else {
            return;
        };
        if self.files.iter().any(|f| f.name == name) {
            self.preview = Some(preview_export(data_dir, &name));
        } else {
            self.selected = None;
            self.preview = None;
        }
    }

    pub(super) fn select(&mut self, data_dir: &Path, name: &str) {
        if !self.files.iter().any(|f| f.name == name) {
            self.selected = None;
            self.preview = None;
            return;
        }
        self.selected = Some(name.to_string());
        self.preview = Some(preview_export(data_dir, name));
    }

    pub(super) fn selected_entry(&self) -> Option<&ExportEntry> {
        self.selected
            .as_deref()
            .and_then(|name| self.files.iter().find(|f| f.name == name))
    }
}

fn extension_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(super) fn is_text_export(name: &str) -> bool {
    TEXT_EXTENSIONS.contains(&extension_of(name).as_str())
}

pub(super) fn file_badge(name: &str) -> String {
    match extension_of(name).as_str() {
        "" => "FILE".into(),
        "md" | "markdown" => "MD".into(),
        "htm" | "html" => "HTML".into(),
        other => other.to_ascii_uppercase(),
    }
}

pub(super) fn human_size(bytes: u64) -> String {
    const KIB: f64 = 1024.;
    const MIB: f64 = 1024. * 1024.;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB)
    }
}

pub(super) fn format_modified(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return "unknown time".into();
    };
    let local: chrono::DateTime<chrono::Local> = time.into();
    local.format("%Y-%m-%d %H:%M").to_string()
}

/// Lists regular files directly inside `<data_dir>/exports`, newest first.
/// A missing folder is an empty list.
pub(super) fn scan_exports(data_dir: &Path) -> Vec<ExportEntry> {
    let dir = data_dir.join("exports");
    let Ok(read) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in read.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Regular files only: never follow a symlink out of the folder.
        if !file_type.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        files.push(ExportEntry {
            text: is_text_export(&name),
            badge: file_badge(&name),
            size: meta.len(),
            modified: meta.modified().ok(),
            name,
            path,
        });
    }
    files.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.name.cmp(&b.name))
    });
    files
}

fn validate_export_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err("The file name must be a plain name inside the exports folder.".into());
    }
    let mut components = Path::new(name).components();
    if !matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    ) {
        return Err("The file name must be a plain name inside the exports folder.".into());
    }
    Ok(())
}

pub(super) fn export_path(data_dir: &Path, name: &str) -> Result<PathBuf, String> {
    validate_export_name(name)?;
    Ok(data_dir.join("exports").join(name))
}

/// Resolves `name` inside `<data_dir>/exports` and refuses anything that is
/// not a regular file directly inside that folder (including symlink escapes).
pub(super) fn validate_export_path(data_dir: &Path, name: &str) -> Result<PathBuf, String> {
    validate_export_name(name)?;
    let dir = data_dir.join("exports");
    let canonical_dir = std::fs::canonicalize(&dir)
        .map_err(|_| "The exports folder is not available.".to_string())?;
    let path = canonical_dir.join(name);
    let meta =
        std::fs::symlink_metadata(&path).map_err(|_| format!("{name} is no longer there."))?;
    if !meta.file_type().is_file() {
        return Err(format!("{name} is not a regular file."));
    }
    let canonical =
        std::fs::canonicalize(&path).map_err(|e| format!("Could not resolve {name}: {e}"))?;
    if canonical.parent() != Some(canonical_dir.as_path()) || !canonical.starts_with(&canonical_dir)
    {
        return Err(format!("{name} is outside the exports folder."));
    }
    Ok(canonical)
}

pub(super) fn preview_export(data_dir: &Path, name: &str) -> ExportPreview {
    let path = match validate_export_path(data_dir, name) {
        Ok(path) => path,
        Err(err) => return ExportPreview::Error(err),
    };
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if !is_text_export(name) {
        return ExportPreview::Binary {
            badge: file_badge(name),
            size,
        };
    }
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(err) => return ExportPreview::Error(format!("Could not open {name}: {err}")),
    };
    let mut buf = Vec::new();
    let mut reader = file.take(PREVIEW_LIMIT as u64 + 1);
    if let Err(err) = reader.read_to_end(&mut buf) {
        return ExportPreview::Error(format!("Could not read {name}: {err}"));
    }
    let truncated = buf.len() > PREVIEW_LIMIT;
    if truncated {
        buf.truncate(PREVIEW_LIMIT);
    }
    ExportPreview::Text {
        text: String::from_utf8_lossy(&buf).into_owned(),
        truncated,
        total: size,
    }
}

pub(super) fn read_export_text(data_dir: &Path, name: &str) -> Result<String, String> {
    if !is_text_export(name) {
        return Err(format!("{name} is binary; copy its path instead."));
    }
    let path = validate_export_path(data_dir, name)?;
    let size = std::fs::metadata(&path)
        .map_err(|e| format!("Could not read {name}: {e}"))?
        .len();
    if size > COPY_LIMIT {
        return Err(format!(
            "{name} is too large to copy ({})",
            human_size(size)
        ));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("Could not read {name}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn delete_export_file(data_dir: &Path, name: &str) -> Result<(), String> {
    let path = validate_export_path(data_dir, name)?;
    std::fs::remove_file(&path).map_err(|e| format!("Could not delete {name}: {e}"))
}

/// Opens `path` with the OS handler. Tests never spawn an opener.
pub(super) fn open_path_with_os(path: &Path) -> Result<(), String> {
    if cfg!(test) {
        return Err("opening files is disabled in tests".into());
    }
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg(path);
        command
    } else if cfg!(target_os = "windows") {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", ""]).arg(path);
        command
    } else {
        let mut command = Command::new("xdg-open");
        command.arg(path);
        command
    };
    crate::win_console::hide_window(&mut command);
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start the opener: {e}"))
}

impl NexqlDesktopApp {
    pub(super) fn refresh_exports_state(&mut self) {
        self.exports.refresh(&self.env.data_dir);
    }

    pub(super) fn refresh_exports(&mut self, cx: &mut Context<Self>) {
        self.refresh_exports_state();
        cx.notify();
    }

    pub(super) fn open_exports_panel(&mut self, cx: &mut Context<Self>) {
        if self.active_rail == RailSection::Settings {
            self.active_rail = RailSection::Sql;
        }
        self.show_result_tab(ResultTab::Exports);
        cx.notify();
    }

    pub(super) fn select_export(&mut self, name: &str, cx: &mut Context<Self>) {
        self.exports.select(&self.env.data_dir, name);
        cx.notify();
    }

    pub(super) fn delete_export(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match delete_export_file(&self.env.data_dir, name) {
            Ok(()) => {
                if self.exports.selected.as_deref() == Some(name) {
                    self.exports.selected = None;
                    self.exports.preview = None;
                }
                self.refresh_exports_state();
                self.log(format!("Deleted export {name}."));
                cx.notify();
                Ok(())
            }
            Err(err) => {
                self.log(format!("Could not delete {name}: {err}"));
                cx.notify();
                Err(err)
            }
        }
    }

    pub(super) fn clear_exports(&mut self, cx: &mut Context<Self>) -> Result<usize, String> {
        let names: Vec<String> = self.exports.files.iter().map(|f| f.name.clone()).collect();
        let mut removed = 0;
        let mut first_err = None;
        for name in names {
            match delete_export_file(&self.env.data_dir, &name) {
                Ok(()) => removed += 1,
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }
        self.exports.selected = None;
        self.exports.preview = None;
        self.refresh_exports_state();
        if removed > 0 {
            self.log(format!("Deleted {removed} exported file(s)."));
        }
        if let Some(err) = &first_err {
            self.log(format!("Could not delete every export: {err}"));
        }
        cx.notify();
        match first_err {
            Some(err) => Err(err),
            None => Ok(removed),
        }
    }

    pub(super) fn copy_export_contents(&mut self, name: &str, cx: &mut Context<Self>) {
        match read_export_text(&self.env.data_dir, name) {
            Ok(text) => {
                let bytes = text.len() as u64;
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                self.log(format!(
                    "Copied {name} ({}) to the clipboard.",
                    human_size(bytes)
                ));
            }
            Err(err) => self.log(format!("Could not copy {name}: {err}")),
        }
        cx.notify();
    }

    pub(super) fn copy_export_path(&mut self, name: &str, cx: &mut Context<Self>) {
        match export_path(&self.env.data_dir, name) {
            Ok(path) => {
                let text = path.display().to_string();
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
                self.log(format!("Copied {text}."));
            }
            Err(err) => self.log(format!("Could not copy the path of {name}: {err}")),
        }
        cx.notify();
    }

    pub(super) fn open_export_file(&mut self, name: &str, cx: &mut Context<Self>) {
        match validate_export_path(&self.env.data_dir, name) {
            Ok(path) => {
                if let Err(err) = open_path_with_os(&path) {
                    self.log(format!("Could not open {name}: {err}"));
                }
            }
            Err(err) => self.log(format!("Could not open {name}: {err}")),
        }
        cx.notify();
    }

    pub(super) fn open_exports_folder(&mut self, cx: &mut Context<Self>) {
        let dir = self.env.data_dir.join("exports");
        if !dir.is_dir() {
            self.warn("The exports folder is empty or does not exist yet.", cx);
            return;
        }
        if let Err(err) = open_path_with_os(&dir) {
            self.warn(format!("Could not open the exports folder: {err}"), cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn render_exports_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.palette;
        let muted = self.c(p.fg_muted);
        let border = self.c(p.border);
        let mono = cx.theme().mono_font_family.clone();
        let count = self.exports.files.len();

        let toolbar = h_flex()
            .px_3()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(
                Icon::new(LucideIcon::FolderOpen)
                    .size(zpx(14.))
                    .text_color(self.c(p.accent)),
            )
            .child(
                div()
                    .text_ui()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Exports"),
            )
            .child(self.muted(format!("{count} file{}", if count == 1 { "" } else { "s" })))
            .child(div().flex_1())
            .child(
                self.icon_label_button(
                    "exports-refresh-btn",
                    LucideIcon::RefreshCw,
                    "Refresh",
                    Btn::Ghost,
                )
                .h(zpx(24.))
                .on_click(cx.listener(|this, _, _, cx| this.refresh_exports(cx))),
            )
            .child(
                self.icon_label_button(
                    "exports-open-folder-btn",
                    LucideIcon::FolderOpen,
                    "Open folder",
                    Btn::Ghost,
                )
                .h(zpx(24.))
                .on_click(cx.listener(|this, _, _, cx| this.open_exports_folder(cx))),
            )
            .child(
                self.button("exports-clear-all-btn", "Clear all", Btn::Normal)
                    .h(zpx(24.))
                    .when(count == 0, |el| el.opacity(0.5))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let _ = this.clear_exports(cx);
                    })),
            );

        let mut list = v_flex()
            .id("exports-file-list")
            .debug_selector(|| "exports-file-list".into())
            .flex_1()
            .min_h_0()
            .scrolls("exports-file-list");
        if self.exports.files.is_empty() {
            list = list.child(self.empty_state(
                LucideIcon::FolderOpen,
                "No exports yet",
                "Files you export from the results panel appear here.",
            ));
        } else {
            for (idx, entry) in self.exports.files.iter().enumerate() {
                let name = entry.name.clone();
                let selected = self.exports.selected.as_deref() == Some(entry.name.as_str());
                let hover = self.hover_bg();
                let row = h_flex()
                    .id(("export-row", idx))
                    .control(Role::ListItem, entry.name.clone())
                    .aria_selected(selected)
                    .debug_selector(move || format!("export-row-{idx}"))
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(self.ca(p.border, 0.6))
                    .hover(move |s| s.bg(hover))
                    .when(selected, |el| el.bg(self.selected_bg()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_export(&name, cx);
                    }))
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded(zpx(4.))
                            .bg(self.ca(p.accent, 0.12))
                            .text_color(self.c(p.accent))
                            .text_label()
                            .font_weight(FontWeight::MEDIUM)
                            .child(entry.badge.clone()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .truncate()
                                    .text_small()
                                    .font_family(mono.clone())
                                    .child(entry.name.clone()),
                            )
                            .child(div().text_small().text_color(muted).child(format!(
                                "{} · {}",
                                human_size(entry.size),
                                format_modified(entry.modified)
                            ))),
                    );
                list = list.child(row);
            }
        }

        let left = v_flex()
            .w(zpx(300.))
            .min_w(zpx(220.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(border)
            .child(list);

        let mut right = v_flex().flex_1().min_w_0().h_full();
        if let Some(entry) = self.exports.selected_entry() {
            let name = entry.name.clone();
            let path_text = entry.path.display().to_string();
            let header = v_flex()
                .px_3()
                .py_2()
                .gap_1()
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_ui()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(entry.name.clone()),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(zpx(4.))
                                .bg(self.ca(p.accent, 0.12))
                                .text_color(self.c(p.accent))
                                .text_label()
                                .font_weight(FontWeight::MEDIUM)
                                .child(entry.badge.clone()),
                        ),
                )
                .child(div().text_small().text_color(muted).child(format!(
                    "{} ({}) · modified {}",
                    human_size(entry.size),
                    entry.size,
                    format_modified(entry.modified)
                )))
                .child(
                    div()
                        .text_small()
                        .font_family(mono.clone())
                        .text_color(muted)
                        .child(path_text.clone()),
                );

            let actions = h_flex()
                .px_3()
                .py_1p5()
                .gap_1()
                .flex_wrap()
                .items_center()
                .border_b_1()
                .border_color(border)
                .child(
                    self.icon_label_button(
                        "export-copy-contents-btn",
                        LucideIcon::ClipboardCopy,
                        "Copy contents",
                        if entry.text {
                            Btn::Normal
                        } else {
                            Btn::Disabled
                        },
                    )
                    .h(zpx(24.))
                    .on_click(cx.listener({
                        let name = name.clone();
                        move |this, _, _, cx| this.copy_export_contents(&name, cx)
                    })),
                )
                .child(
                    self.icon_label_button(
                        "export-copy-path-btn",
                        LucideIcon::Copy,
                        "Copy path",
                        Btn::Normal,
                    )
                    .h(zpx(24.))
                    .on_click(cx.listener({
                        let name = name.clone();
                        move |this, _, _, cx| this.copy_export_path(&name, cx)
                    })),
                )
                .child(
                    self.icon_label_button(
                        "export-open-btn",
                        LucideIcon::ExternalLink,
                        "Open",
                        Btn::Normal,
                    )
                    .h(zpx(24.))
                    .on_click(cx.listener({
                        let name = name.clone();
                        move |this, _, _, cx| this.open_export_file(&name, cx)
                    })),
                )
                .child(
                    self.icon_label_button(
                        "export-delete-btn",
                        LucideIcon::Trash,
                        "Delete",
                        Btn::Danger,
                    )
                    .h(zpx(24.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let _ = this.delete_export(&name, cx);
                    })),
                );

            let preview: AnyElement = match self.exports.preview.as_ref() {
                Some(ExportPreview::Text {
                    text,
                    truncated,
                    total,
                }) => {
                    let mut body = v_flex().flex_1().min_h_0();
                    if *truncated {
                        body = body.child(
                            div()
                                .px_3()
                                .py_1()
                                .bg(self.ca(p.warn, 0.08))
                                .text_small()
                                .text_color(self.c(p.warn))
                                .child(format!(
                                    "Preview truncated: showing the first {} of {}.",
                                    human_size(PREVIEW_LIMIT as u64),
                                    human_size(*total)
                                )),
                        );
                    }
                    let text_body = if text.is_empty() {
                        v_flex().p_3().child(self.muted("(empty file)"))
                    } else {
                        v_flex()
                            .p_3()
                            .font_family(mono.clone())
                            .text_small()
                            .line_height(zpx(18.))
                            .children(
                                text.lines()
                                    .map(|line| div().whitespace_nowrap().child(line.to_string())),
                            )
                    };
                    body.child(
                        div()
                            .id("export-preview-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_scroll()
                            .child(text_body),
                    )
                    .into_any_element()
                }
                Some(ExportPreview::Binary { badge, size }) => v_flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_6()
                    .child(
                        Icon::new(LucideIcon::FileArchive)
                            .size(zpx(30.))
                            .text_color(self.ca(p.fg_muted, 0.6)),
                    )
                    .child(
                        div()
                            .text_ui()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{badge} file")),
                    )
                    .child(self.muted(format!("{} ({} bytes)", human_size(*size), size)))
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_small()
                            .text_color(muted)
                            .child(path_text),
                    )
                    .into_any_element(),
                Some(ExportPreview::Error(err)) => v_flex()
                    .p_4()
                    .child(
                        div()
                            .text_small()
                            .text_color(self.c(p.err))
                            .child(err.clone()),
                    )
                    .into_any_element(),
                None => self
                    .empty_state(
                        LucideIcon::FileText,
                        "Nothing to preview",
                        "Select the file again to read its contents.",
                    )
                    .into_any_element(),
            };

            right = right.child(header).child(actions).child(preview);
        } else {
            right = right.child(self.empty_state(
                LucideIcon::FileText,
                "No file selected",
                "Pick an export on the left to preview it.",
            ));
        }

        v_flex()
            .size_full()
            .bg(self.c(p.bg0))
            .child(toolbar)
            .child(h_flex().flex_1().min_h_0().child(left).child(right))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn write_export(data_dir: &Path, name: &str, bytes: &[u8], secs: u64) -> PathBuf {
        let dir = data_dir.join("exports");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
        path
    }

    #[test]
    fn exports_scan_sorts_newest_first_and_previews_text_and_binary() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        write_export(data, "old.csv", b"id,name\n1,Ada\n", 100);
        write_export(data, "new.json", b"{\"id\":1}\n", 300);
        write_export(data, "mid.sql", b"INSERT INTO t VALUES (1);\n", 200);
        write_export(data, "book.xlsx", b"PK\x03\x04not-a-real-workbook", 250);
        write_export(data, "b.csv", b"b\n", 100);
        write_export(data, "a.csv", b"a\n", 100);

        let files = scan_exports(data);
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "new.json",
                "book.xlsx",
                "mid.sql",
                "a.csv",
                "b.csv",
                "old.csv"
            ]
        );
        assert_eq!(files[0].badge, "JSON");
        assert_eq!(files[1].badge, "XLSX");
        assert!(!files[1].text);
        assert!(files[1].modified.is_some());

        let preview = preview_export(data, "old.csv");
        assert_eq!(
            preview,
            ExportPreview::Text {
                text: "id,name\n1,Ada\n".into(),
                truncated: false,
                total: 14,
            }
        );

        let binary = preview_export(data, "book.xlsx");
        assert_eq!(
            binary,
            ExportPreview::Binary {
                badge: "XLSX".into(),
                size: 23,
            }
        );
    }

    #[test]
    fn oversized_text_preview_is_truncated_and_delete_stays_inside_exports() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let mut big = vec![b'x'; PREVIEW_LIMIT + 100];
        big.extend_from_slice(b"\n");
        let path = write_export(data, "big.txt", &big, 50);
        assert!(path.exists());

        let ExportPreview::Text {
            text,
            truncated,
            total,
        } = preview_export(data, "big.txt")
        else {
            panic!("expected a text preview");
        };
        assert!(truncated);
        assert_eq!(text.len(), PREVIEW_LIMIT);
        assert_eq!(total, big.len() as u64);

        let secret = data.join("secret.txt");
        std::fs::write(&secret, b"keep me").unwrap();
        assert!(delete_export_file(data, "../secret.txt").is_err());
        assert!(delete_export_file(data, "sub/nested.txt").is_err());
        assert!(secret.exists());

        #[cfg(unix)]
        {
            let link = data.join("exports").join("link.txt");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            assert!(matches!(
                preview_export(data, "link.txt"),
                ExportPreview::Error(_)
            ));
            assert!(delete_export_file(data, "link.txt").is_err());
            assert!(secret.exists());
            assert!(
                scan_exports(data)
                    .iter()
                    .all(|entry| entry.name != "link.txt")
            );
        }

        delete_export_file(data, "big.txt").unwrap();
        assert!(!path.exists());
        assert!(scan_exports(data).iter().all(|f| f.name != "big.txt"));
    }

    #[test]
    fn missing_exports_folder_is_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scan_exports(dir.path()).is_empty());
        assert!(matches!(
            preview_export(dir.path(), "missing.csv"),
            ExportPreview::Error(_)
        ));
    }
}
