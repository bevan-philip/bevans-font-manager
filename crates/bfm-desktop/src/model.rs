//! The desktop app's pure state and decisions: what is installed, which rows
//! are visible, and the text the app shows. Nothing here touches GPUI, the
//! database or the file system.

use std::collections::{HashMap, HashSet};

use bfm_core::FontId;
use bfm_core::install::InstallResult;
use bfm_core::library::{FileError, FontRow};

/// Which rows the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    Installed,
    NotInstalled,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Scope::All, Scope::Installed, Scope::NotInstalled];

    pub fn label(self) -> &'static str {
        match self {
            Scope::All => "All fonts",
            Scope::Installed => "Installed",
            Scope::NotInstalled => "Not installed",
        }
    }
}

/// Whether one face is installed, as far as the app knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallState {
    NotChecked,
    Installed,
    NotInstalled,
}

impl InstallState {
    pub fn label(self) -> &'static str {
        match self {
            InstallState::NotChecked => "Not checked",
            InstallState::Installed => "Installed",
            InstallState::NotInstalled => "Not installed",
        }
    }

    /// The badge a list row shows; unchecked faces show none.
    pub fn badge(self) -> Option<Badge> {
        match self {
            InstallState::NotChecked => None,
            InstallState::Installed => Some(Badge::Installed),
            InstallState::NotInstalled => Some(Badge::NotInstalled),
        }
    }
}

/// A row's install badge. The view maps each to a tag style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    Installed,
    NotInstalled,
}

impl Badge {
    pub fn label(self) -> &'static str {
        match self {
            Badge::Installed => "Installed",
            Badge::NotInstalled => "Not installed",
        }
    }
}

/// What the app knows about installed faces. The system scan is slow, so it
/// runs only on demand; until then only faces the app itself installed are
/// known. Import, reload and restore reset this to `Unscanned`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Knowledge {
    /// No scan has run. `marked` are faces installed in this session.
    Unscanned { marked: HashSet<FontId> },
    /// A scan ran; faces absent from the map were imported after it.
    Scanned(HashMap<FontId, bool>),
}

impl Default for Knowledge {
    fn default() -> Self {
        Knowledge::Unscanned {
            marked: HashSet::new(),
        }
    }
}

impl Knowledge {
    pub fn state(&self, id: FontId) -> InstallState {
        let known = match self {
            Knowledge::Unscanned { marked } => marked.contains(&id).then_some(true),
            Knowledge::Scanned(map) => map.get(&id).copied(),
        };
        match known {
            None => InstallState::NotChecked,
            Some(true) => InstallState::Installed,
            Some(false) => InstallState::NotInstalled,
        }
    }

    pub fn is_scanned(&self) -> bool {
        matches!(self, Knowledge::Scanned(_))
    }

    /// Marks faces as installed without a rescan.
    pub fn mark_installed(&mut self, ids: impl IntoIterator<Item = FontId>) {
        match self {
            Knowledge::Unscanned { marked } => marked.extend(ids),
            Knowledge::Scanned(map) => map.extend(ids.into_iter().map(|id| (id, true))),
        }
    }
}

/// The joined text a search matches against: family, subfamily, full name,
/// PostScript name and format.
fn search_text(row: &FontRow) -> String {
    [
        row.family_name.as_str(),
        row.subfamily_name.as_str(),
        row.full_name.as_deref().unwrap_or(""),
        row.postscript_name.as_deref().unwrap_or(""),
        row.format.as_str(),
    ]
    .join(" ")
    .to_lowercase()
}

/// The rows to show. A trimmed, case-insensitive substring search; a scope
/// other than All keeps only rows whose state is known and matches it.
pub fn filter_rows(
    rows: &[FontRow],
    query: &str,
    scope: Scope,
    knowledge: &Knowledge,
) -> Vec<FontRow> {
    let query = query.trim().to_lowercase();
    rows.iter()
        .filter(|row| match scope {
            Scope::All => true,
            Scope::Installed => knowledge.state(row.font_id) == InstallState::Installed,
            Scope::NotInstalled => knowledge.state(row.font_id) == InstallState::NotInstalled,
        })
        .filter(|row| search_text(row).contains(&query))
        .cloned()
        .collect()
}

/// How many rows each scope would show, in [`Scope::ALL`] order, ignoring
/// the search.
pub fn scope_counts(rows: &[FontRow], knowledge: &Knowledge) -> [usize; 3] {
    Scope::ALL.map(|scope| match scope {
        Scope::All => rows.len(),
        Scope::Installed => rows
            .iter()
            .filter(|row| knowledge.state(row.font_id) == InstallState::Installed)
            .count(),
        Scope::NotInstalled => rows
            .iter()
            .filter(|row| knowledge.state(row.font_id) == InstallState::NotInstalled)
            .count(),
    })
}

/// A scope button's label: with its count once a scan has run, since before
/// that the installed counts are incomplete.
pub fn scope_label(scope: Scope, count: usize, scanned: bool) -> String {
    if scanned {
        format!("{} {count}", scope.label())
    } else {
        scope.label().to_string()
    }
}

/// After re-filtering: keep the selection if it is still visible, otherwise
/// select the first visible row.
pub fn reselect(visible: &[FontRow], previous: Option<FontId>) -> Option<usize> {
    previous
        .and_then(|id| visible.iter().position(|row| row.font_id == id))
        .or_else(|| (!visible.is_empty()).then_some(0))
}

/// What the right-hand side shows when no face is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyState {
    Loading,
    EmptyLibrary,
    NoMatches,
}

impl EmptyState {
    pub fn for_rows(total: usize) -> Self {
        if total == 0 {
            Self::EmptyLibrary
        } else {
            Self::NoMatches
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Loading => "Select a font",
            Self::EmptyLibrary => "Build a font collection",
            Self::NoMatches => "No matching fonts",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Loading => "Import font files or a folder to start a collection.",
            Self::EmptyLibrary => {
                "Import a font or folder, or drop files into this window. \
                 TTF, OTF, TTC and OTC are supported."
            }
            Self::NoMatches => "Change the search or installed filter.",
        }
    }

    /// Whether the empty state offers an import button.
    pub fn offers_import(self) -> bool {
        self == Self::EmptyLibrary
    }
}

pub fn count_label(visible: usize, total: usize) -> String {
    format!("{visible} of {total} font faces")
}

/// `Subfamily · FORMAT`. The install state is a separate badge.
pub fn row_detail(row: &FontRow) -> String {
    format!(
        "{}  ·  {}",
        row.subfamily_name,
        row.format.as_str().to_uppercase()
    )
}

/// The facts the preview shows as tags: PostScript name (when present),
/// format, file and face.
pub fn metadata_tags(row: &FontRow) -> Vec<String> {
    row.postscript_name
        .iter()
        .cloned()
        .chain([
            row.format.as_str().to_uppercase(),
            format!("file {}", row.font_file_id),
            format!("face {}", row.collection_index),
        ])
        .collect()
}

/// Ready-made preview texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplePreset {
    Pangram,
    Alphabet,
    Numerals,
    Paragraph,
}

impl SamplePreset {
    pub const ALL: [SamplePreset; 4] = [
        SamplePreset::Pangram,
        SamplePreset::Alphabet,
        SamplePreset::Numerals,
        SamplePreset::Paragraph,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SamplePreset::Pangram => "Pangram",
            SamplePreset::Alphabet => "Alphabet",
            SamplePreset::Numerals => "Numerals",
            SamplePreset::Paragraph => "Paragraph",
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            SamplePreset::Pangram => {
                "The quick brown fox
jumps over the lazy dog.
0123456789 & @ # ! ?"
            }
            SamplePreset::Alphabet => {
                "ABCDEFGHIJKLM
NOPQRSTUVWXYZ
abcdefghijklm
nopqrstuvwxyz"
            }
            SamplePreset::Numerals => {
                "0123456789
½ ¼ ¾ % ‰ + − × ÷ = ≠
$ € £ ¥ ¢ # & @ § ¶
( ) [ ] { } “ ” ‘ ’ « » … – —"
            }
            SamplePreset::Paragraph => {
                "Typography is the craft of endowing human language with a durable                  visual form. A good typeface disappears into the reading; a great                  one rewards the reader who stops to look."
            }
        }
    }
}

/// Size shortcuts beside the size slider, in pixels.
pub const QUICK_SIZES: [f32; 3] = [24., 48., 72.];

pub fn faces_in_file(rows: &[FontRow], file: bfm_core::FontFileId) -> usize {
    rows.iter().filter(|row| row.font_file_id == file).count()
}

/// The outcome of importing a batch of dropped or picked paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub imported: usize,
    pub skipped: usize,
    pub failures: Vec<String>,
}

impl ImportSummary {
    pub fn status(&self) -> String {
        format!(
            "Imported {} files; skipped {} duplicates; {} errors.",
            self.imported,
            self.skipped,
            self.failures.len()
        )
    }
}

pub fn scan_status(faces: usize, unreadable: usize) -> String {
    format!("Checked {faces} faces; {unreadable} system files unreadable.")
}

pub fn file_failures(errors: &[FileError]) -> Vec<String> {
    errors.iter().map(ToString::to_string).collect()
}

/// The failure lines and the status line after an install.
pub fn install_report(result: &InstallResult) -> (Vec<String>, String) {
    let failures: Vec<String> = result
        .failed
        .iter()
        .map(|f| format!("Face {}: {}", f.font_id, f.message))
        .chain(
            result
                .not_found
                .iter()
                .map(|id| format!("File {id} no longer exists")),
        )
        .collect();
    let status = format!(
        "Installed {} faces; {} already installed; {} errors.",
        result.installed.len(),
        result.already_installed.len(),
        failures.len()
    );
    (failures, status)
}

/// At most 20 lines, then "...and N more errors". The full count is in the
/// status line.
pub fn failure_dialog_text(failures: &[String]) -> String {
    const SHOWN: usize = 20;
    let mut lines: Vec<String> = failures.iter().take(SHOWN).cloned().collect();
    if failures.len() > SHOWN {
        lines.push(format!("...and {} more errors", failures.len() - SHOWN));
    }
    lines.join("\n")
}

/// A backup file name typed or picked by the user.
pub fn validate_backup_filename(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty()
        || name == "."
        || name == ".."
        || name.chars().any(|c| r#"/\:*?"<>|"#.contains(c))
    {
        Err("enter a filename without directory separators or reserved characters")
    } else {
        Ok(())
    }
}

/// Appends `.age` unless the name already ends with it (case-insensitive).
pub fn with_age_suffix(name: &str) -> String {
    if name.to_lowercase().ends_with(".age") {
        name.to_string()
    } else {
        format!("{name}.age")
    }
}

/// `fonts-YYYY-MM-DD-HHMMSS.db.age` for a local time.
pub fn default_backup_name(
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
) -> String {
    format!("fonts-{year:04}-{month:02}-{day:02}-{hour:02}{minute:02}{second:02}.db.age")
}

/// The export form's problems, checked in order: first passphrase, then the
/// repeat. `None` means the form can be submitted.
pub fn passphrase_problem(first: &str, repeat: &str) -> Option<&'static str> {
    if first.is_empty() {
        Some("Enter a passphrase.")
    } else if first != repeat {
        Some("Passphrases do not match.")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bfm_core::FontFileId;
    use bfm_core::fontparse::FontFormat;

    fn row(id: i64, family: &str, subfamily: &str, format: FontFormat) -> FontRow {
        FontRow {
            font_id: FontId(id),
            family_name: family.into(),
            subfamily_name: subfamily.into(),
            full_name: Some(format!("{family} {subfamily}")),
            postscript_name: Some(format!("{family}-{subfamily}")),
            font_file_id: FontFileId(id),
            format,
            collection_index: 0,
        }
    }

    fn rows() -> Vec<FontRow> {
        vec![
            row(1, "Go", "Regular", FontFormat::Ttf),
            row(2, "Go", "Bold", FontFormat::Ttc),
            row(3, "Inter", "Italic", FontFormat::Otf),
        ]
    }

    fn ids(rows: &[FontRow]) -> Vec<i64> {
        rows.iter().map(|r| r.font_id.0).collect()
    }

    #[test]
    fn search_is_trimmed_case_insensitive_and_covers_format() {
        let k = Knowledge::default();
        assert_eq!(
            ids(&filter_rows(&rows(), "  go BOLD ", Scope::All, &k)),
            [2]
        );
        assert_eq!(ids(&filter_rows(&rows(), "otf", Scope::All, &k)), [3]);
        assert_eq!(
            ids(&filter_rows(&rows(), "inter-ital", Scope::All, &k)),
            [3]
        );
        assert_eq!(ids(&filter_rows(&rows(), "", Scope::All, &k)), [1, 2, 3]);
    }

    #[test]
    fn scopes_hide_unknown_rows() {
        let unscanned = Knowledge::default();
        assert!(filter_rows(&rows(), "", Scope::Installed, &unscanned).is_empty());
        assert!(filter_rows(&rows(), "", Scope::NotInstalled, &unscanned).is_empty());

        let scanned = Knowledge::Scanned([(FontId(1), true), (FontId(2), false)].into());
        assert_eq!(
            ids(&filter_rows(&rows(), "", Scope::Installed, &scanned)),
            [1]
        );
        assert_eq!(
            ids(&filter_rows(&rows(), "", Scope::NotInstalled, &scanned)),
            [2]
        );
    }

    #[test]
    fn marking_installed_works_before_and_after_a_scan() {
        let mut k = Knowledge::default();
        k.mark_installed([FontId(3)]);
        assert_eq!(k.state(FontId(3)), InstallState::Installed);
        assert_eq!(k.state(FontId(1)), InstallState::NotChecked);
        assert!(!k.is_scanned());

        let mut k = Knowledge::Scanned([(FontId(1), false)].into());
        k.mark_installed([FontId(1)]);
        assert_eq!(k.state(FontId(1)), InstallState::Installed);
    }

    #[test]
    fn reselect_keeps_a_visible_selection_or_takes_the_first() {
        let visible = rows();
        assert_eq!(reselect(&visible, Some(FontId(3))), Some(2));
        assert_eq!(reselect(&visible, Some(FontId(9))), Some(0));
        assert_eq!(reselect(&visible, None), Some(0));
        assert_eq!(reselect(&[], Some(FontId(1))), None);
    }

    #[test]
    fn labels_match_the_go_app() {
        let r = row(4, "Go", "Bold", FontFormat::Ttc);
        assert_eq!(row_detail(&r), "Bold  ·  TTC");
        assert_eq!(metadata_tags(&r), ["Go-Bold", "TTC", "file 4", "face 0"]);
        assert_eq!(count_label(2, 886), "2 of 886 font faces");
        assert_eq!(EmptyState::for_rows(0), EmptyState::EmptyLibrary);
        assert_eq!(EmptyState::for_rows(3), EmptyState::NoMatches);
    }

    #[test]
    fn badges_and_scope_counts_follow_knowledge() {
        assert_eq!(InstallState::NotChecked.badge(), None);
        assert_eq!(InstallState::Installed.badge(), Some(Badge::Installed));
        assert_eq!(
            InstallState::NotInstalled.badge(),
            Some(Badge::NotInstalled)
        );

        assert_eq!(scope_counts(&rows(), &Knowledge::default()), [3, 0, 0]);
        let scanned = Knowledge::Scanned([(FontId(1), true), (FontId(2), false)].into());
        assert_eq!(scope_counts(&rows(), &scanned), [3, 1, 1]);
        assert_eq!(scope_label(Scope::Installed, 1, true), "Installed 1");
        assert_eq!(scope_label(Scope::Installed, 0, false), "Installed");
    }

    #[test]
    fn only_the_empty_library_offers_import() {
        assert!(EmptyState::EmptyLibrary.offers_import());
        assert!(!EmptyState::NoMatches.offers_import());
        assert!(!EmptyState::Loading.offers_import());
    }

    #[test]
    fn failure_dialog_is_capped_at_twenty_lines() {
        let failures: Vec<String> = (0..25).map(|i| format!("e{i}")).collect();
        let text = failure_dialog_text(&failures);
        assert_eq!(text.lines().count(), 21);
        assert!(text.ends_with("...and 5 more errors"));
        assert_eq!(failure_dialog_text(&failures[..2]), "e0\ne1");
    }

    #[test]
    fn install_report_counts_failures_and_missing_files() {
        let result = InstallResult {
            installed: vec![FontId(1)],
            already_installed: vec![FontId(2), FontId(3)],
            not_found: vec![FontFileId(9)],
            failed: vec![bfm_core::install::InstallFailure {
                font_id: FontId(4),
                message: "denied".into(),
            }],
        };
        let (failures, status) = install_report(&result);
        assert_eq!(failures, ["Face 4: denied", "File 9 no longer exists"]);
        assert_eq!(status, "Installed 1 faces; 2 already installed; 2 errors.");
    }

    #[test]
    fn backup_filenames_are_validated() {
        for bad in [
            "", "  ", ".", "..", "a/b", r"a\b", "a:b", "a*", "a?", "a\"", "a<", "a>", "a|",
        ] {
            assert!(validate_backup_filename(bad).is_err(), "{bad:?}");
        }
        assert!(validate_backup_filename("fonts.db.age").is_ok());
        assert_eq!(with_age_suffix("fonts.db"), "fonts.db.age");
        assert_eq!(with_age_suffix("fonts.DB.AGE"), "fonts.DB.AGE");
        assert_eq!(
            default_backup_name(2026, 11, 28, 9, 5, 7),
            "fonts-2026-11-28-090507.db.age"
        );
    }

    #[test]
    fn passphrases_must_be_present_and_match() {
        assert_eq!(passphrase_problem("", ""), Some("Enter a passphrase."));
        assert_eq!(
            passphrase_problem("a", "b"),
            Some("Passphrases do not match.")
        );
        assert_eq!(passphrase_problem("a", "a"), None);
    }
}
