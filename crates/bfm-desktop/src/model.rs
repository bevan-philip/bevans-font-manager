//! The desktop app's pure state and decisions: what is installed, which rows
//! are visible, how they group into families, and the text the app shows.
//! Nothing here touches GPUI, the database or the file system.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use bfm_core::fontparse::normalize_comparison;
use bfm_core::install::{InstallProgress, InstallResult, InstalledSource};
use bfm_core::library::{FileError, FontRow};
use bfm_core::sysfonts::InstalledSet;
use bfm_core::{FontFileId, FontId};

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
    Unknown,
    Installed,
    NotInstalled,
}

impl InstallState {
    /// The badge a list row shows; faces of unknown state show none.
    pub fn badge(self) -> Option<Badge> {
        match self {
            InstallState::Unknown => None,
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
    /// Some of a family's faces are installed.
    Partial {
        installed: usize,
        total: usize,
    },
}

impl Badge {
    pub fn label(self) -> String {
        match self {
            Badge::Installed => "Installed".into(),
            Badge::NotInstalled => "Not installed".into(),
            Badge::Partial { installed, total } => format!("{installed} of {total} installed"),
        }
    }
}

/// A family row's badge, from its faces' states: installed when every face
/// is, not installed when every face is known not to be, partial when some
/// are. Otherwise (nothing installed, something unchecked) there is none.
pub fn family_badge(faces: &[FontRow], knowledge: &Knowledge) -> Option<Badge> {
    let total = faces.len();
    let count = |state| faces.iter().filter(|f| knowledge.state(f) == state).count();
    let installed = count(InstallState::Installed);
    if total == 0 {
        None
    } else if installed == total {
        Some(Badge::Installed)
    } else if installed > 0 {
        Some(Badge::Partial { installed, total })
    } else if count(InstallState::NotInstalled) == total {
        Some(Badge::NotInstalled)
    } else {
        None
    }
}

/// What a finished scan of the system fonts found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub installed: InstalledSet,
    /// One line per system font file that could not be read.
    pub unreadable: Vec<String>,
}

/// What the app knows about installed faces. The system fonts are scanned in
/// the background when the window opens, on refresh and after each install.
/// A face is matched by name, so faces imported after a scan are known too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Knowledge {
    /// The first scan has not finished.
    #[default]
    Checking,
    /// The latest successful scan, plus faces installed since.
    Known(ScanReport),
    /// No scan has succeeded.
    Unavailable(String),
}

impl Knowledge {
    pub fn state(&self, row: &FontRow) -> InstallState {
        match self {
            Knowledge::Known(report) if report.installed.contains(row) => InstallState::Installed,
            Knowledge::Known(_) => InstallState::NotInstalled,
            Knowledge::Checking | Knowledge::Unavailable(_) => InstallState::Unknown,
        }
    }

    pub fn is_known(&self) -> bool {
        matches!(self, Knowledge::Known(_))
    }

    /// What an install should check against: what is known, so it need not
    /// scan again, or a fresh scan when nothing is.
    pub fn install_source(&self) -> InstalledSource {
        match self {
            Knowledge::Known(report) => InstalledSource::Known(report.installed.clone()),
            Knowledge::Checking | Knowledge::Unavailable(_) => InstalledSource::Scan,
        }
    }

    /// Takes in a finished scan. A failed scan keeps what an earlier one
    /// found, so a failed rescan never hides known states.
    pub fn after_scan(self, scan: Result<ScanReport, String>) -> Knowledge {
        match (self, scan) {
            (_, Ok(report)) => Knowledge::Known(report),
            (known @ Knowledge::Known(_), Err(_)) => known,
            (_, Err(error)) => Knowledge::Unavailable(error),
        }
    }

    /// Marks faces as installed until the next scan reports them. Nothing is
    /// marked before a scan has succeeded, since the other faces' states are
    /// still unknown.
    pub fn mark_installed<'a>(&mut self, rows: impl IntoIterator<Item = &'a FontRow>) {
        if let Knowledge::Known(report) = self {
            report
                .installed
                .0
                .extend(rows.into_iter().map(FontRow::key));
        }
    }
}

/// A note the status bar shows about the system font scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanNote {
    Checking,
    /// The scan finished but some system files could not be read.
    Unreadable(Vec<String>),
    Failed(String),
}

impl ScanNote {
    /// The note for `knowledge`, while a scan is or is not `running`. A
    /// clean, finished scan needs none.
    pub fn of(knowledge: &Knowledge, running: bool) -> Option<Self> {
        match knowledge {
            _ if running => Some(ScanNote::Checking),
            Knowledge::Checking => Some(ScanNote::Checking),
            Knowledge::Known(report) if report.unreadable.is_empty() => None,
            Knowledge::Known(report) => Some(ScanNote::Unreadable(report.unreadable.clone())),
            Knowledge::Unavailable(error) => Some(ScanNote::Failed(error.clone())),
        }
    }

    pub fn label(&self) -> String {
        match self {
            ScanNote::Checking => "Checking installed fonts…".into(),
            ScanNote::Unreadable(files) => {
                format!(
                    "{} unreadable",
                    plural(files.len(), "system font", "system fonts")
                )
            }
            ScanNote::Failed(_) => "Installed fonts unknown".into(),
        }
    }

    pub fn tooltip(&self) -> String {
        match self {
            ScanNote::Checking => "Scanning the system font folders".into(),
            ScanNote::Unreadable(_) => "Their faces are not counted as installed. \
                                        Click for the list."
                .into(),
            ScanNote::Failed(error) => format!("The system fonts could not be scanned: {error}"),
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
            Scope::Installed => knowledge.state(row) == InstallState::Installed,
            Scope::NotInstalled => knowledge.state(row) == InstallState::NotInstalled,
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
            .filter(|row| knowledge.state(row) == InstallState::Installed)
            .count(),
        Scope::NotInstalled => rows
            .iter()
            .filter(|row| knowledge.state(row) == InstallState::NotInstalled)
            .count(),
    })
}

/// A scope button's label: with its count once install states are known.
pub fn scope_label(scope: Scope, count: usize, known: bool) -> String {
    if known {
        format!("{} {count}", scope.label())
    } else {
        scope.label().to_string()
    }
}

/// The identity of a family: its normalised typographic family name, so
/// "Inter" and "inter" are one family, as they are in a face key. Grouping by
/// typographic family matches Windows Settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FamilyKey(String);

impl FamilyKey {
    pub fn of(row: &FontRow) -> Self {
        Self(normalize_comparison(&row.family_name))
    }
}

/// The listed faces of one family, in library order (by width, weight, then
/// upright before italic). Never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Family {
    pub key: FamilyKey,
    /// The family name as its first face spells it.
    pub name: String,
    pub faces: Vec<FontRow>,
}

impl Family {
    pub fn face_ids(&self) -> Vec<FontId> {
        self.faces.iter().map(|f| f.font_id).collect()
    }

    /// The files holding these faces, each once, in ID order.
    pub fn files(&self) -> Vec<FontFileId> {
        self.faces
            .iter()
            .map(|f| f.font_file_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// Groups rows into families in the order each family first appears; each
/// family keeps its faces in row order.
pub fn group_families(rows: Vec<FontRow>) -> Vec<Family> {
    let mut index: HashMap<FamilyKey, usize> = HashMap::new();
    let mut families: Vec<Family> = Vec::new();
    for row in rows {
        let key = FamilyKey::of(&row);
        match index.get(&key) {
            Some(&ix) => families[ix].faces.push(row),
            None => {
                index.insert(key.clone(), families.len());
                families.push(Family {
                    key,
                    name: row.family_name.clone(),
                    faces: vec![row],
                });
            }
        }
    }
    families
}

/// One row of the list: a family, or a face of an expanded family. The
/// indices are into the families the items were built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListItem {
    Family(usize),
    Face { family: usize, face: usize },
}

/// The list's rows: every family, each followed by its faces when expanded.
pub fn list_items(families: &[Family], expanded: &HashSet<FamilyKey>) -> Vec<ListItem> {
    families
        .iter()
        .enumerate()
        .flat_map(|(ix, family)| {
            let faces = if expanded.contains(&family.key) {
                family.faces.len()
            } else {
                0
            };
            std::iter::once(ListItem::Family(ix))
                .chain((0..faces).map(move |face| ListItem::Face { family: ix, face }))
        })
        .collect()
}

/// What is selected: a whole family, or one face of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Family(FamilyKey),
    Face { family: FamilyKey, font: FontId },
}

impl Selection {
    pub fn family(&self) -> &FamilyKey {
        match self {
            Selection::Family(key) | Selection::Face { family: key, .. } => key,
        }
    }

    /// The selection a list item stands for.
    pub fn of(families: &[Family], item: ListItem) -> Self {
        match item {
            ListItem::Family(ix) => Selection::Family(families[ix].key.clone()),
            ListItem::Face { family, face } => Selection::Face {
                family: families[family].key.clone(),
                font: families[family].faces[face].font_id,
            },
        }
    }
}

/// The item showing `selection`, if it is listed.
pub fn position(families: &[Family], items: &[ListItem], selection: &Selection) -> Option<usize> {
    items
        .iter()
        .position(|&item| Selection::of(families, item) == *selection)
}

/// After the list changes: keep the selection if it is still listed, else
/// select its family if that is (the face was collapsed or filtered away),
/// else the first row.
pub fn reselect(
    families: &[Family],
    items: &[ListItem],
    previous: Option<&Selection>,
) -> Option<usize> {
    previous
        .and_then(|selection| {
            position(families, items, selection).or_else(|| {
                let family = Selection::Family(selection.family().clone());
                position(families, items, &family)
            })
        })
        .or_else(|| (!items.is_empty()).then_some(0))
}

/// What the right or left arrow key does to the list, as in a file tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeMove {
    Expand(FamilyKey),
    Collapse(FamilyKey),
    Select(usize),
    Nothing,
}

/// Right: expands a collapsed family, or steps into an expanded one.
pub fn tree_right(
    families: &[Family],
    items: &[ListItem],
    expanded: &HashSet<FamilyKey>,
    current: usize,
) -> TreeMove {
    match items.get(current) {
        Some(&ListItem::Family(ix)) if !expanded.contains(&families[ix].key) => {
            TreeMove::Expand(families[ix].key.clone())
        }
        Some(ListItem::Family(_)) => TreeMove::Select(current + 1),
        Some(ListItem::Face { .. }) | None => TreeMove::Nothing,
    }
}

/// Left: collapses an expanded family, or steps out of a face to its family.
pub fn tree_left(
    families: &[Family],
    items: &[ListItem],
    expanded: &HashSet<FamilyKey>,
    current: usize,
) -> TreeMove {
    match items.get(current) {
        Some(&ListItem::Family(ix)) if expanded.contains(&families[ix].key) => {
            TreeMove::Collapse(families[ix].key.clone())
        }
        Some(&ListItem::Face { family, .. }) => items
            .iter()
            .position(|&item| item == ListItem::Family(family))
            .map_or(TreeMove::Nothing, TreeMove::Select),
        Some(ListItem::Family(_)) | None => TreeMove::Nothing,
    }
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

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

pub fn count_label(families: &[Family], total: usize) -> String {
    let faces: usize = families.iter().map(|f| f.faces.len()).sum();
    format!(
        "{}  ·  {faces} of {total} font faces",
        plural(families.len(), "family", "families")
    )
}

/// A family row's second line: how many of its faces are listed.
pub fn family_detail(family: &Family) -> String {
    plural(family.faces.len(), "style", "styles")
}

/// A face row's second line: `FORMAT · PostScript name`. The install state is
/// a separate badge.
pub fn face_detail(row: &FontRow) -> String {
    let format = row.format.as_str().to_uppercase();
    match &row.postscript_name {
        Some(name) => format!("{format}  ·  {name}"),
        None => format,
    }
}

/// The facts the family preview shows as tags: styles, formats and files.
pub fn family_tags(family: &Family) -> Vec<String> {
    let formats: BTreeSet<String> = family
        .faces
        .iter()
        .map(|f| f.format.as_str().to_uppercase())
        .collect();
    vec![
        family_detail(family),
        formats.into_iter().collect::<Vec<_>>().join(", "),
        plural(family.files().len(), "file", "files"),
    ]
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

pub fn faces_in_files(rows: &[FontRow], files: &[FontFileId]) -> usize {
    rows.iter()
        .filter(|row| files.contains(&row.font_file_id))
        .count()
}

/// Confirms deleting a family's files. A collection can hold faces of other
/// families, which go too, so the message says when they do.
pub fn delete_family_message(family: &Family, rows: &[FontRow]) -> String {
    let files = family.files();
    let all = faces_in_files(rows, &files);
    let listed = family.faces.len();
    let others = if all > listed {
        format!(" Those files hold {all} faces in all, including other families.")
    } else {
        String::new()
    };
    format!(
        "Remove the {} holding the {} of {} from the library?{others} \
         This cannot be undone. Installed system fonts remain installed.",
        plural(files.len(), "file", "files"),
        plural(listed, "listed face", "listed faces"),
        family.name,
    )
}

pub fn delete_status(files: usize) -> String {
    if files == 1 {
        "Font file removed from the library.".into()
    } else {
        format!("{files} font files removed from the library.")
    }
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

/// The status line while faces are written: the count, then an estimate of
/// the time left once a face has been written. `elapsed` is measured from the
/// first report, after the system fonts were scanned.
pub fn install_progress_status(progress: InstallProgress, elapsed: Duration) -> String {
    let count = format!("Installing fonts: {} of {}", progress.done, progress.total);
    match time_left(progress, elapsed) {
        Some(left) => format!("{count}, {}", describe_time_left(left)),
        None => format!("{count}..."),
    }
}

/// The progress bar's value, from 0 to 100.
pub fn install_percent(progress: InstallProgress) -> f32 {
    if progress.total == 0 {
        100.
    } else {
        progress.done as f32 / progress.total as f32 * 100.
    }
}

/// The time left at the rate so far. None before the first face is written
/// and once the last is.
fn time_left(progress: InstallProgress, elapsed: Duration) -> Option<Duration> {
    let InstallProgress { done, total } = progress;
    if done == 0 || done >= total {
        return None;
    }
    let remaining = u32::try_from(total - done).ok()?;
    let per_face = elapsed / u32::try_from(done).ok()?;
    Some(per_face * remaining)
}

fn describe_time_left(left: Duration) -> String {
    match left.as_secs() {
        0..60 => "less than a minute left".into(),
        secs => {
            let minutes = (secs + 30) / 60;
            if minutes == 1 {
                "about 1 minute left".into()
            } else {
                format!("about {minutes} minutes left")
            }
        }
    }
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
    use bfm_core::fontparse::FontFormat;

    fn row(id: i64, family: &str, subfamily: &str, format: FontFormat) -> FontRow {
        FontRow {
            font_id: FontId(id),
            family_name: family.into(),
            subfamily_name: subfamily.into(),
            full_name: Some(format!("{family} {subfamily}")),
            postscript_name: Some(format!("{family}-{subfamily}")),
            font_file_id: FontFileId(id),
            file_sha256: String::new(),
            format,
            collection_index: 0,
            style: Default::default(),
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

    /// A finished scan that found the faces of `rows` with these IDs.
    fn known(installed: &[i64]) -> Knowledge {
        Knowledge::Known(ScanReport {
            installed: InstalledSet(
                rows()
                    .iter()
                    .filter(|r| installed.contains(&r.font_id.0))
                    .map(FontRow::key)
                    .collect(),
            ),
            unreadable: Vec::new(),
        })
    }

    #[test]
    fn search_is_trimmed_case_insensitive_and_covers_format() {
        let k = Knowledge::Checking;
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
    fn scopes_hide_rows_until_states_are_known() {
        for unknown in [Knowledge::Checking, Knowledge::Unavailable("no".into())] {
            assert!(filter_rows(&rows(), "", Scope::Installed, &unknown).is_empty());
            assert!(filter_rows(&rows(), "", Scope::NotInstalled, &unknown).is_empty());
        }
        let scanned = known(&[1]);
        assert_eq!(
            ids(&filter_rows(&rows(), "", Scope::Installed, &scanned)),
            [1]
        );
        assert_eq!(
            ids(&filter_rows(&rows(), "", Scope::NotInstalled, &scanned)),
            [2, 3]
        );
    }

    #[test]
    fn faces_match_a_scan_by_name_including_faces_imported_after_it() {
        let k = known(&[1]);
        let reimported = row(99, "GO", "regular", FontFormat::Otf);
        assert_eq!(k.state(&reimported), InstallState::Installed);
        let new = row(100, "Go", "Black", FontFormat::Otf);
        assert_eq!(k.state(&new), InstallState::NotInstalled);
    }

    #[test]
    fn marking_installed_needs_a_finished_scan() {
        let inter = &rows()[2];
        let mut checking = Knowledge::Checking;
        checking.mark_installed([inter]);
        assert_eq!(checking.state(inter), InstallState::Unknown);

        let mut k = known(&[]);
        k.mark_installed([inter]);
        assert_eq!(k.state(inter), InstallState::Installed);
        assert_eq!(k.state(&rows()[0]), InstallState::NotInstalled);
    }

    #[test]
    fn installs_reuse_known_states_and_scan_otherwise() {
        let mut k = known(&[1]);
        k.mark_installed([&rows()[2]]);
        let Knowledge::Known(report) = &k else {
            unreachable!()
        };
        // Faces marked installed since the scan count too.
        assert_eq!(
            k.install_source(),
            InstalledSource::Known(report.installed.clone())
        );
        assert_eq!(Knowledge::Checking.install_source(), InstalledSource::Scan);
        assert_eq!(
            Knowledge::Unavailable("denied".into()).install_source(),
            InstalledSource::Scan
        );
    }

    #[test]
    fn a_failed_rescan_keeps_the_last_known_states() {
        let failed = || Err("denied".to_string());
        assert_eq!(
            Knowledge::Checking.after_scan(failed()),
            Knowledge::Unavailable("denied".into())
        );
        assert_eq!(known(&[1]).after_scan(failed()), known(&[1]));
        let fresh = match known(&[2]) {
            Knowledge::Known(report) => Ok(report),
            _ => unreachable!(),
        };
        assert_eq!(known(&[1]).after_scan(fresh.clone()), known(&[2]));
        assert_eq!(
            Knowledge::Unavailable("x".into()).after_scan(fresh),
            known(&[2])
        );
    }

    #[test]
    fn the_status_bar_notes_running_unreadable_and_failed_scans() {
        assert_eq!(
            ScanNote::of(&Knowledge::Checking, true),
            Some(ScanNote::Checking)
        );
        // A rescan shows the old states and says it is checking.
        assert_eq!(ScanNote::of(&known(&[1]), true), Some(ScanNote::Checking));
        assert_eq!(ScanNote::of(&known(&[1]), false), None);
        let unreadable = Knowledge::Known(ScanReport {
            installed: InstalledSet::default(),
            unreadable: vec!["a.ttf: bad".into(), "b.ttf: bad".into()],
        });
        let note = ScanNote::of(&unreadable, false).unwrap();
        assert_eq!(note.label(), "2 system fonts unreadable");
        let failed = ScanNote::of(&Knowledge::Unavailable("denied".into()), false).unwrap();
        assert_eq!(failed.label(), "Installed fonts unknown");
        assert!(failed.tooltip().ends_with("denied"));
    }

    fn key(name: &str) -> FamilyKey {
        FamilyKey(name.into())
    }

    fn expanded(names: &[&str]) -> HashSet<FamilyKey> {
        names.iter().map(|n| key(n)).collect()
    }

    #[test]
    fn rows_group_into_families_by_normalised_name_in_row_order() {
        let mut input = rows();
        input.push(row(4, "go", "Italic", FontFormat::Ttf));
        let families = group_families(input);
        let shape: Vec<(&str, Vec<i64>)> = families
            .iter()
            .map(|f| (f.name.as_str(), ids(&f.faces)))
            .collect();
        assert_eq!(shape, [("Go", vec![1, 2, 4]), ("Inter", vec![3])]);
        assert_eq!(families[0].key, key("go"));
        assert!(group_families(Vec::new()).is_empty());
    }

    #[test]
    fn only_expanded_families_list_their_faces() {
        let families = group_families(rows());
        assert_eq!(
            list_items(&families, &HashSet::new()),
            [ListItem::Family(0), ListItem::Family(1)]
        );
        assert_eq!(
            list_items(&families, &expanded(&["go"])),
            [
                ListItem::Family(0),
                ListItem::Face { family: 0, face: 0 },
                ListItem::Face { family: 0, face: 1 },
                ListItem::Family(1),
            ]
        );
    }

    #[test]
    fn reselect_keeps_the_selection_falls_back_to_its_family_or_the_first_row() {
        let families = group_families(rows());
        let open = list_items(&families, &expanded(&["go"]));
        let closed = list_items(&families, &HashSet::new());
        let bold = Selection::Face {
            family: key("go"),
            font: FontId(2),
        };
        assert_eq!(reselect(&families, &open, Some(&bold)), Some(2));
        // Collapsed: the face's family is selected instead.
        assert_eq!(reselect(&families, &closed, Some(&bold)), Some(0));
        let inter = Selection::Family(key("inter"));
        assert_eq!(reselect(&families, &closed, Some(&inter)), Some(1));
        let gone = Selection::Family(key("nope"));
        assert_eq!(reselect(&families, &closed, Some(&gone)), Some(0));
        assert_eq!(reselect(&families, &closed, None), Some(0));
        assert_eq!(reselect(&[], &[], Some(&inter)), None);
        assert_eq!(Selection::of(&families, open[2]), bold);
    }

    #[test]
    fn arrow_keys_expand_enter_leave_and_collapse_families() {
        let families = group_families(rows());
        let none = HashSet::new();
        let go = expanded(&["go"]);
        let closed = list_items(&families, &none);
        let open = list_items(&families, &go);
        assert_eq!(
            tree_right(&families, &closed, &none, 0),
            TreeMove::Expand(key("go"))
        );
        assert_eq!(tree_right(&families, &open, &go, 0), TreeMove::Select(1));
        assert_eq!(tree_right(&families, &open, &go, 2), TreeMove::Nothing);
        assert_eq!(
            tree_left(&families, &open, &go, 0),
            TreeMove::Collapse(key("go"))
        );
        assert_eq!(tree_left(&families, &open, &go, 2), TreeMove::Select(0));
        assert_eq!(tree_left(&families, &closed, &none, 1), TreeMove::Nothing);
        assert_eq!(tree_left(&families, &closed, &none, 9), TreeMove::Nothing);
    }

    #[test]
    fn family_badges_summarise_their_faces() {
        let go = &group_families(rows())[0].faces;
        assert_eq!(family_badge(go, &Knowledge::Checking), None);
        assert_eq!(
            family_badge(go, &known(&[1])),
            Some(Badge::Partial {
                installed: 1,
                total: 2
            })
        );
        assert_eq!(family_badge(go, &known(&[1, 2])), Some(Badge::Installed));
        assert_eq!(family_badge(go, &known(&[])), Some(Badge::NotInstalled));
        assert_eq!(
            Badge::Partial {
                installed: 3,
                total: 5
            }
            .label(),
            "3 of 5 installed"
        );
    }

    #[test]
    fn labels_describe_faces_and_families() {
        let r = row(4, "Go", "Bold", FontFormat::Ttc);
        assert_eq!(face_detail(&r), "TTC  ·  Go-Bold");
        assert_eq!(metadata_tags(&r), ["Go-Bold", "TTC", "file 4", "face 0"]);
        let families = group_families(rows());
        assert_eq!(
            count_label(&families, 886),
            "2 families  ·  3 of 886 font faces"
        );
        assert_eq!(
            count_label(&families[1..], 3),
            "1 family  ·  1 of 3 font faces"
        );
        assert_eq!(family_detail(&families[0]), "2 styles");
        assert_eq!(family_detail(&families[1]), "1 style");
        assert_eq!(
            family_tags(&families[0]),
            ["2 styles", "TTC, TTF", "2 files"]
        );
        assert_eq!(EmptyState::for_rows(0), EmptyState::EmptyLibrary);
        assert_eq!(EmptyState::for_rows(3), EmptyState::NoMatches);
    }

    #[test]
    fn deleting_a_family_warns_about_other_faces_in_its_files() {
        // Go Bold shares a collection with an Inter face.
        let mut all = rows();
        all[2].font_file_id = FontFileId(2);
        let families = group_families(all.clone());
        assert_eq!(families[0].files(), [FontFileId(1), FontFileId(2)]);
        assert_eq!(
            delete_family_message(&families[0], &all),
            "Remove the 2 files holding the 2 listed faces of Go from the library? \
             Those files hold 3 faces in all, including other families. \
             This cannot be undone. Installed system fonts remain installed."
        );
        let alone = group_families(rows());
        assert!(!delete_family_message(&alone[1], &rows()).contains("other families"));
        assert_eq!(delete_status(1), "Font file removed from the library.");
        assert_eq!(delete_status(2), "2 font files removed from the library.");
    }

    #[test]
    fn badges_and_scope_counts_follow_knowledge() {
        assert_eq!(InstallState::Unknown.badge(), None);
        assert_eq!(InstallState::Installed.badge(), Some(Badge::Installed));
        assert_eq!(
            InstallState::NotInstalled.badge(),
            Some(Badge::NotInstalled)
        );

        assert_eq!(scope_counts(&rows(), &Knowledge::Checking), [3, 0, 0]);
        assert_eq!(scope_counts(&rows(), &known(&[1])), [3, 1, 2]);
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
    fn install_progress_estimates_the_time_left_from_the_rate_so_far() {
        let at = |done, total| InstallProgress { done, total };
        assert_eq!(
            install_progress_status(at(0, 40), Duration::ZERO),
            "Installing fonts: 0 of 40..."
        );
        // 10 faces in 20 s leaves 30 faces, about 60 s.
        assert_eq!(
            install_progress_status(at(10, 40), Duration::from_secs(20)),
            "Installing fonts: 10 of 40, about 1 minute left"
        );
        assert_eq!(
            install_progress_status(at(10, 400), Duration::from_secs(20)),
            "Installing fonts: 10 of 400, about 13 minutes left"
        );
        assert_eq!(
            install_progress_status(at(39, 40), Duration::from_secs(20)),
            "Installing fonts: 39 of 40, less than a minute left"
        );
        // The announcement to running apps follows the last face.
        assert_eq!(
            install_progress_status(at(40, 40), Duration::from_secs(20)),
            "Installing fonts: 40 of 40..."
        );
    }

    #[test]
    fn install_percent_fills_the_bar() {
        let at = |done, total| InstallProgress { done, total };
        assert_eq!(install_percent(at(0, 8)), 0.);
        assert_eq!(install_percent(at(2, 8)), 25.);
        assert_eq!(install_percent(at(8, 8)), 100.);
        assert_eq!(install_percent(at(0, 0)), 100.);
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
