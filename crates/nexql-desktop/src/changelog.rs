//! Embedded release notes parsed from `CHANGELOG.md`, search/category filtering,
//! inline formatting spans, in-app feature/setting links, and version-check
//! logic for auto-opening the What's New page after an upgrade.

use crate::palette::PaletteAction;

pub const RAW_CHANGELOG: &str = include_str!("../../../CHANGELOG.md");

/// One release section from `CHANGELOG.md` (including `[Unreleased]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub date: Option<String>,
    pub summary: Option<String>,
    pub images: Vec<ReleaseImage>,
    pub sections: Vec<ReleaseSection>,
}

/// A `![caption](path)` line of a release. The path is from the repository
/// root, and the picture is built into the program (see [`image_bytes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseImage {
    pub caption: String,
    pub path: String,
}

/// The pictures that release notes may show.
const IMAGES: &[(&str, &[u8])] = &[
    (
        "docs/images/0.4.0/results-pins-selection.webp",
        include_bytes!("../../../docs/images/0.4.0/results-pins-selection.webp"),
    ),
    (
        "docs/images/0.4.0/nexql-ai-sign-in.webp",
        include_bytes!("../../../docs/images/0.4.0/nexql-ai-sign-in.webp"),
    ),
];

/// The WebP bytes of the picture at `path`, if the program has it.
pub fn image_bytes(path: &str) -> Option<&'static [u8]> {
    IMAGES.iter().find(|(p, _)| *p == path).map(|(_, b)| *b)
}

fn parse_image(line: &str) -> Option<ReleaseImage> {
    let (caption, path) = line
        .strip_prefix("![")?
        .strip_suffix(')')?
        .split_once("](")?;
    Some(ReleaseImage {
        caption: caption.to_string(),
        path: path.to_string(),
    })
}

impl Release {
    pub fn is_unreleased(&self) -> bool {
        self.version.eq_ignore_ascii_case("unreleased")
    }

    pub fn item_count(&self) -> usize {
        self.sections.iter().map(|s| s.items.len()).sum()
    }
}

/// A subsection under a release (`Security`, `New`, `Changed`, `Fixed`, …).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseSection {
    pub heading: String,
    pub items: Vec<ReleaseItem>,
}

/// One bullet item, split into an optional bold lead-in and body text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseItem {
    pub lead: Option<String>,
    pub body: String,
}

/// Filter chips shown in the What's New toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CategoryFilter {
    #[default]
    All,
    Security,
    New,
    Changed,
    Fixed,
}

impl CategoryFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Security,
        Self::New,
        Self::Changed,
        Self::Fixed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Security => "Security",
            Self::New => "New",
            Self::Changed => "Changed",
            Self::Fixed => "Fixed",
        }
    }

    pub fn matches_heading(self, heading: &str) -> bool {
        let lower = heading.to_ascii_lowercase();
        match self {
            Self::All => true,
            Self::Security => lower.contains("security"),
            Self::New => {
                lower.contains("new")
                    || lower.contains("from ")
                    || lower.contains("highlight")
                    || (!lower.contains("security")
                        && !lower.contains("change")
                        && !lower.contains("fix"))
            }
            Self::Changed => lower.contains("change"),
            Self::Fixed => lower.contains("fix"),
        }
    }
}

/// An inline formatted span parsed from a changelog bullet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    Text(String),
    Code(String),
    Bold(String),
}

/// Parses `` `code` `` and `**bold**` spans inside changelog text.
pub fn inline_spans(text: &str) -> Vec<InlineSpan> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`'
            && let Some(rel) = text[i + 1..].find('`')
        {
            if !buf.is_empty() {
                out.push(InlineSpan::Text(std::mem::take(&mut buf)));
            }
            out.push(InlineSpan::Code(text[i + 1..i + 1 + rel].to_string()));
            i += rel + 2;
            continue;
        }
        if text[i..].starts_with("**")
            && let Some(rel) = text[i + 2..].find("**")
        {
            if !buf.is_empty() {
                out.push(InlineSpan::Text(std::mem::take(&mut buf)));
            }
            out.push(InlineSpan::Bold(text[i + 2..i + 2 + rel].to_string()));
            i += rel + 4;
            continue;
        }
        let ch = text[i..].chars().next().expect("valid char boundary");
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        out.push(InlineSpan::Text(buf));
    }
    out
}

/// Clickable in-app shortcut to a feature or settings page mentioned in a
/// changelog item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureLink {
    pub label: &'static str,
    pub action: PaletteAction,
}

/// Resolves a changelog item to a relevant in-app feature or settings page.
pub fn feature_link(item: &ReleaseItem, section_heading: &str) -> Option<FeatureLink> {
    let hay = format!(
        "{} {} {}",
        section_heading,
        item.lead.as_deref().unwrap_or(""),
        item.body
    )
    .to_ascii_lowercase();

    let has = |needle: &str| hay.contains(needle);
    let link = |label: &'static str, action: PaletteAction| Some(FeatureLink { label, action });

    if has("settings › integrations") || has("settings > integrations") || has("allow control") {
        return link(
            "Settings › Integrations",
            PaletteAction::OpenSettingsPage("integrations"),
        );
    }
    if has("nexql ai")
        || has("settings › ai")
        || has("model picker")
        || has("openai")
        || has("default models")
        || has("agent cli")
    {
        return link(
            "Settings › AI assistant",
            PaletteAction::OpenSettingsPage("ai"),
        );
    }
    if has("multi-database chat")
        || has("pinned chat")
        || has("follow-up suggestions")
        || has("nexql bot")
        || has("hypopg")
        || has("agent mode")
        || has("clipboard image")
    {
        return link("Open NexQL Bot", PaletteAction::ToggleAiDrawer);
    }
    if has("cmd shortcuts")
        || has("keymap")
        || has("snippets")
        || has("format on save")
        || has("word wrap")
        || has("indentation")
    {
        return link(
            "Settings › Editor & keys",
            PaletteAction::OpenSettingsPage("editor"),
        );
    }
    if has("record and reset shortcuts") || has("press `f1`") || has("keyboard shortcuts") {
        return link("Keyboard shortcuts", PaletteAction::OpenShortcuts);
    }
    if has("theme") || has("appearance") || has("interface and editor fonts") || has("zoom") {
        return link(
            "Settings › Appearance",
            PaletteAction::OpenSettingsPage("appearance"),
        );
    }
    if has("connect at startup") || has("connection folders") || has("idle") {
        return link(
            "Settings › Connections",
            PaletteAction::OpenSettingsPage("connections"),
        );
    }
    if has("hipaa") || has("privacy") || has("less memory") {
        return link(
            "Settings › Privacy & data",
            PaletteAction::OpenSettingsPage("privacy"),
        );
    }
    if has("health page") {
        return link("Open Health", PaletteAction::OpenHealth);
    }
    if has("notifications") || has("listen and notify") {
        return link("Open Notifications", PaletteAction::OpenNotifications);
    }
    if has("dry run") {
        return link("Dry run", PaletteAction::DryRun);
    }
    if has("lock forecast") {
        return link("Lock forecast", PaletteAction::LockForecast);
    }
    if has("data compare") {
        return link("Data compare", PaletteAction::OpenDataCompare);
    }
    if has("table transfer") {
        return link("Table transfer", PaletteAction::OpenTransfer);
    }
    if has("search data") {
        return link("Data search", PaletteAction::OpenDataSearch);
    }
    if has("server log") {
        return link("Server log", PaletteAction::OpenServerLog);
    }
    if has("scheduled jobs") || has("pg_cron") {
        return link("Scheduled jobs", PaletteAction::OpenScheduledJobs);
    }
    if has("find and replace") {
        return link("Find & replace", PaletteAction::Find);
    }
    if has("cell value panel") {
        return link("Cell value panel", PaletteAction::ToggleValuePanel);
    }
    if has("object dependencies") {
        return link("Dependencies", PaletteAction::ShowDependencies);
    }
    if has("erd") {
        return link("Open ERD", PaletteAction::OpenErd);
    }
    if has("psql") {
        return link("Open psql", PaletteAction::OpenPsqlPane);
    }
    if has("backup") {
        return link("Backup & restore", PaletteAction::OpenBackupRestore);
    }
    if has("notebook") {
        return link("Notebooks", PaletteAction::OpenNotebooks);
    }
    if has("dashboard") {
        return link("Dashboard", PaletteAction::OpenDashboard);
    }
    if has("new window") {
        return link("New window", PaletteAction::NewWindow);
    }
    if has("format sql") {
        return link("Format SQL", PaletteAction::FormatSql);
    }
    None
}

/// Filters a release's sections and items by search query and category chip.
pub fn filter_release(release: &Release, query: &str, category: CategoryFilter) -> Release {
    let q = query.trim().to_ascii_lowercase();
    let version_matches = !q.is_empty() && release.version.to_ascii_lowercase().contains(&q);
    let sections = release
        .sections
        .iter()
        .filter(|s| category.matches_heading(&s.heading))
        .filter_map(|s| {
            let heading_matches = !q.is_empty() && s.heading.to_ascii_lowercase().contains(&q);
            let items: Vec<ReleaseItem> = s
                .items
                .iter()
                .filter(|item| {
                    q.is_empty()
                        || version_matches
                        || heading_matches
                        || item
                            .lead
                            .as_deref()
                            .is_some_and(|l| l.to_ascii_lowercase().contains(&q))
                        || item.body.to_ascii_lowercase().contains(&q)
                })
                .cloned()
                .collect();
            (!items.is_empty()).then(|| ReleaseSection {
                heading: s.heading.clone(),
                items,
            })
        })
        .collect();
    Release {
        version: release.version.clone(),
        date: release.date.clone(),
        summary: release.summary.clone(),
        // Pictures belong to the whole release, not to a search or a category.
        images: if q.is_empty() && category == CategoryFilter::All {
            release.images.clone()
        } else {
            Vec::new()
        },
        sections,
    }
}

/// Parses `CHANGELOG.md` in Keep-a-Changelog format, keeping every release
/// including `[Unreleased]`.
pub fn parse_changelog(raw: &str) -> Vec<Release> {
    let mut releases = Vec::new();
    let mut current: Option<Release> = None;
    let mut current_section: Option<ReleaseSection> = None;
    let mut summary_lines: Vec<String> = Vec::new();

    let flush_section =
        |rel: &mut Option<Release>, sec: &mut Option<ReleaseSection>, summary: &mut Vec<String>| {
            if let Some(r) = rel.as_mut() {
                if !summary.is_empty() && r.summary.is_none() {
                    r.summary = Some(summary.join(" "));
                }
                summary.clear();
                if let Some(s) = sec.take()
                    && !s.items.is_empty()
                {
                    r.sections.push(s);
                }
            }
        };

    let flush_release = |rel: &mut Option<Release>,
                         sec: &mut Option<ReleaseSection>,
                         summary: &mut Vec<String>,
                         out: &mut Vec<Release>| {
        flush_section(rel, sec, summary);
        if let Some(r) = rel.take() {
            out.push(r);
        }
    };

    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## ") {
            flush_release(
                &mut current,
                &mut current_section,
                &mut summary_lines,
                &mut releases,
            );
            let (version, date) = parse_release_heading(rest);
            current = Some(Release {
                version,
                date,
                summary: None,
                images: Vec::new(),
                sections: Vec::new(),
            });
            continue;
        }
        if current.is_none() {
            continue;
        }
        if let Some(image) = parse_image(trimmed) {
            if let Some(release) = current.as_mut() {
                release.images.push(image);
            }
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("### ") {
            flush_section(&mut current, &mut current_section, &mut summary_lines);
            current_section = Some(ReleaseSection {
                heading: heading.trim().to_string(),
                items: Vec::new(),
            });
            continue;
        }
        if let Some(bullet) = trimmed.strip_prefix("- ") {
            if current_section.is_none() {
                flush_section(&mut current, &mut current_section, &mut summary_lines);
                current_section = Some(ReleaseSection {
                    heading: "Highlights".to_string(),
                    items: Vec::new(),
                });
            }
            if let Some(sec) = current_section.as_mut() {
                sec.items.push(parse_item(bullet));
            }
            continue;
        }
        if !trimmed.is_empty() && current_section.is_none() {
            summary_lines.push(trimmed.to_string());
        }
    }
    flush_release(
        &mut current,
        &mut current_section,
        &mut summary_lines,
        &mut releases,
    );
    releases
}

fn parse_release_heading(rest: &str) -> (String, Option<String>) {
    let rest = rest.trim();
    if let Some(after_open) = rest.strip_prefix('[')
        && let Some((ver, tail)) = after_open.split_once(']')
    {
        let date = tail
            .trim()
            .strip_prefix('-')
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty());
        return (ver.trim().to_string(), date);
    }
    (rest.to_string(), None)
}

fn parse_item(bullet: &str) -> ReleaseItem {
    let bullet = bullet.trim();
    if let Some(after_open) = bullet.strip_prefix("**")
        && let Some((lead, tail)) = after_open.split_once("**")
    {
        let body = tail.trim_start().to_string();
        return ReleaseItem {
            lead: Some(lead.trim().to_string()),
            body,
        };
    }
    ReleaseItem {
        lead: None,
        body: bullet.to_string(),
    }
}

/// Parses the embedded workspace `CHANGELOG.md` (including `[Unreleased]`).
pub fn releases() -> Vec<Release> {
    parse_changelog(RAW_CHANGELOG)
}

/// Whether the What's New page should open automatically on startup.
/// First-run users see onboarding instead of an upgrade changelog.
pub fn should_auto_open(seen_version: Option<&str>, current: &str, onboarding: bool) -> bool {
    if onboarding {
        return false;
    }
    seen_version != Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_picture_in_the_notes_is_built_in() {
        let all = releases();
        let images: Vec<_> = all.iter().flat_map(|r| &r.images).collect();
        assert!(!images.is_empty());
        for image in images {
            assert!(!image.caption.is_empty(), "{}", image.path);
            assert!(image_bytes(&image.path).is_some(), "{}", image.path);
        }
        let release = all.iter().find(|r| r.version == "0.4.0").unwrap();
        assert!(!release.summary.as_ref().unwrap().contains("!["));
        let fixed = filter_release(release, "", CategoryFilter::Fixed);
        assert!(fixed.images.is_empty());
    }

    #[test]
    fn parses_embedded_changelog_including_unreleased() {
        let all = releases();
        assert!(all.len() >= 5, "should include Unreleased + past releases");
        assert!(all[0].is_unreleased(), "first entry is Unreleased");
        assert!(all.iter().any(|r| r.version == "0.4.0"));
        assert!(all.iter().any(|r| r.version == "0.3.2"));
        assert!(all.iter().any(|r| r.version == "0.3.1"));
        assert!(all.iter().any(|r| r.version == "0.3.0"));
        assert!(all.iter().any(|r| r.version == "0.2.3"));
        assert!(all.iter().any(|r| r.version == "0.2.2"));
        assert!(all.iter().any(|r| r.version == "0.2.0"));
    }

    #[test]
    fn filter_release_matches_query_and_category() {
        let r030 = releases()
            .into_iter()
            .find(|r| r.version == "0.3.0")
            .unwrap();
        let dry = filter_release(&r030, "dry run", CategoryFilter::New);
        assert!(dry.item_count() >= 1);
        let none = filter_release(&r030, "dry run", CategoryFilter::Fixed);
        assert_eq!(none.item_count(), 0);
    }

    #[test]
    fn inline_spans_parses_code_and_bold() {
        let spans = inline_spans("Press `Ctrl+K` for **Command palette**.");
        assert_eq!(
            spans,
            vec![
                InlineSpan::Text("Press ".into()),
                InlineSpan::Code("Ctrl+K".into()),
                InlineSpan::Text(" for ".into()),
                InlineSpan::Bold("Command palette".into()),
                InlineSpan::Text(".".into()),
            ]
        );
    }

    #[test]
    fn feature_link_resolves_known_features() {
        let item = ReleaseItem {
            lead: Some("Dry run".into()),
            body: "runs a change and rolls it back.".into(),
        };
        assert_eq!(
            feature_link(&item, "New").map(|l| l.action),
            Some(PaletteAction::DryRun)
        );
        let theme_item = ReleaseItem {
            lead: Some("Follow the system theme:".into()),
            body: "Settings › Appearance".into(),
        };
        assert_eq!(
            feature_link(&theme_item, "New").map(|l| l.action),
            Some(PaletteAction::OpenSettingsPage("appearance"))
        );
    }

    #[test]
    fn should_auto_open_rules() {
        assert!(!should_auto_open(None, "0.3.1", true));
        assert!(should_auto_open(None, "0.3.1", false));
        assert!(should_auto_open(Some("0.3.0"), "0.3.1", false));
        assert!(!should_auto_open(Some("0.3.1"), "0.3.1", false));
    }
}
