//! The OS's fonts: where they live, which faces are installed, and how a
//! newly written font file is registered (rust-port-feature-guide.md §4.7,
//! §4.8).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::fontparse::{self, FaceKey};
use crate::ids::{CancelToken, Cancelled, FontId};
use crate::library::{FileError, FontRow, font_files_under};

/// Where the OS keeps fonts. `install_dir` is always one of `scan_dirs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locations {
    pub scan_dirs: Vec<PathBuf>,
    pub install_dir: PathBuf,
}

/// Windows: `%SystemRoot%\Fonts` and the per-user font folder.
pub fn windows_locations(system_root: Option<&str>, local_app_data: &Path) -> Locations {
    let system_root = system_root
        .filter(|s| !s.is_empty())
        .unwrap_or(r"C:\Windows");
    let install_dir = local_app_data
        .join("Microsoft")
        .join("Windows")
        .join("Fonts");
    Locations {
        scan_dirs: vec![Path::new(system_root).join("Fonts"), install_dir.clone()],
        install_dir,
    }
}

/// macOS: the system and local font folders and `~/Library/Fonts`.
pub fn macos_locations(home: &Path) -> Locations {
    let install_dir = home.join("Library").join("Fonts");
    Locations {
        scan_dirs: vec![
            PathBuf::from("/System/Library/Fonts"),
            PathBuf::from("/Library/Fonts"),
            install_dir.clone(),
        ],
        install_dir,
    }
}

/// Linux: the shared font folders, `$XDG_DATA_HOME/fonts` (falling back to
/// `~/.local/share/fonts`) and `~/.fonts`.
pub fn linux_locations(home: &Path, xdg_data_home: Option<&str>) -> Locations {
    let data_home = xdg_data_home
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"));
    let install_dir = data_home.join("fonts");
    Locations {
        scan_dirs: vec![
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
            install_dir.clone(),
            home.join(".fonts"),
        ],
        install_dir,
    }
}

#[derive(Debug, Error)]
pub enum LocationError {
    #[error("cannot find the home directory")]
    NoHome,
    #[error("LOCALAPPDATA is not set")]
    NoLocalAppData,
}

/// The current OS's font locations, read from the environment.
pub fn discover_locations() -> Result<Locations, LocationError> {
    #[cfg(windows)]
    {
        let local = std::env::var_os("LOCALAPPDATA").ok_or(LocationError::NoLocalAppData)?;
        let root = std::env::var("SystemRoot").ok();
        Ok(windows_locations(root.as_deref(), Path::new(&local)))
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::home_dir().ok_or(LocationError::NoHome)?;
        Ok(macos_locations(&home))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let home = std::env::home_dir().ok_or(LocationError::NoHome)?;
        let xdg = std::env::var("XDG_DATA_HOME").ok();
        Ok(linux_locations(&home, xdg.as_deref()))
    }
}

/// One face found on the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemFace {
    pub path: PathBuf,
    pub collection_index: u32,
    pub family_name: String,
    pub subfamily_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    pub faces: Vec<SystemFace>,
    pub file_errors: Vec<FileError>,
}

impl ScanResult {
    pub fn installed_set(&self) -> InstalledSet {
        InstalledSet(
            self.faces
                .iter()
                .map(|face| FaceKey::new(&face.family_name, &face.subfamily_name))
                .collect(),
        )
    }
}

/// The normalised keys of every installed face.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstalledSet(pub HashSet<FaceKey>);

impl InstalledSet {
    pub fn contains(&self, row: &FontRow) -> bool {
        self.0.contains(&row.key())
    }
}

#[derive(Debug, Error)]
pub enum ScanError {
    #[error(transparent)]
    Cancelled(#[from] Cancelled),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Parses every supported file under the scan directories with the import
/// parser. Missing directories are skipped; unreadable or unparseable files
/// are recorded and do not stop the walk.
pub fn scan(locations: &Locations, cancel: &CancelToken) -> Result<ScanResult, ScanError> {
    let mut result = ScanResult::default();
    for dir in &locations.scan_dirs {
        match std::fs::metadata(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(ScanError::Io {
                    path: dir.clone(),
                    source,
                });
            }
            Ok(_) => {}
        }
        for entry in font_files_under(dir, cancel) {
            let path = match entry? {
                Ok(path) => path,
                Err(error) => {
                    result.file_errors.push(error);
                    continue;
                }
            };
            let parsed = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|data| fontparse::parse(&data).map_err(|e| e.to_string()));
            match parsed {
                Ok(parsed) => {
                    result
                        .faces
                        .extend(parsed.faces.into_iter().map(|face| SystemFace {
                            path: path.clone(),
                            collection_index: face.collection_index,
                            family_name: face.names.family,
                            subfamily_name: face.names.subfamily,
                        }))
                }
                Err(message) => result.file_errors.push(FileError { path, message }),
            }
        }
    }
    Ok(result)
}

/// Whether each library face is installed, by name (not bytes). Pure.
pub fn match_installed(rows: &[FontRow], installed: &InstalledSet) -> HashMap<FontId, bool> {
    rows.iter()
        .map(|row| (row.font_id, installed.contains(row)))
        .collect()
}

/// Registers a font file written into the install directory with the OS.
///
/// - Windows: a value under `HKCU\...\Fonts` holding the absolute path, then
///   (best effort) `AddFontResourceW` and a `WM_FONTCHANGE` broadcast.
/// - Linux: (best effort) `fc-cache -f <dir>`.
/// - macOS: nothing; `~/Library/Fonts` is watched by the OS.
///
/// Never call this from tests: it changes real OS state. Install takes the
/// registration step as a parameter so tests can replace it.
pub fn register_installed(path: &Path, display_name: &str) -> Result<(), String> {
    platform::register(path, display_name)
}

/// The suffix of the Windows registry value name.
pub fn windows_kind_suffix(path: &Path) -> &'static str {
    let is_otf = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("otf"));
    if is_otf { "(OpenType)" } else { "(TrueType)" }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Graphics::Gdi::AddFontResourceW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_FONTCHANGE,
    };

    const FONTS_KEY: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Fonts";

    pub fn register(path: &Path, display_name: &str) -> Result<(), String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let value_name = format!("{display_name} {}", super::windows_kind_suffix(&path));
        let key = windows_registry::CURRENT_USER
            .create(FONTS_KEY)
            .map_err(|e| format!("open fonts registry key: {e}"))?;
        // Per-user entries must hold the absolute path. A bare filename is
        // resolved against %WINDIR%\Fonts, and DirectWrite drops the font.
        key.set_string(&value_name, path.to_string_lossy())
            .map_err(|e| format!("set fonts registry value: {e}"))?;
        register_live_session(&path);
        Ok(())
    }

    /// Best effort: make the font usable now and tell running apps. The
    /// registry value alone already makes the font installed.
    fn register_live_session(path: &Path) {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the
        // call; the broadcast passes no pointers.
        unsafe {
            AddFontResourceW(wide.as_ptr());
            let mut result = 0usize;
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_FONTCHANGE,
                0,
                0,
                SMTO_ABORTIFHUNG,
                1000,
                &mut result,
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::Path;

    pub fn register(_path: &Path, _display_name: &str) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use std::path::Path;

    pub fn register(path: &Path, _display_name: &str) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            let _ = std::process::Command::new("fc-cache")
                .arg("-f")
                .arg(dir)
                .status();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_locations_fall_back_to_c_windows() {
        let local = Path::new(r"C:\Users\me\AppData\Local");
        let locations = windows_locations(None, local);
        assert_eq!(
            locations.scan_dirs[0],
            Path::new(r"C:\Windows").join("Fonts")
        );
        assert_eq!(
            locations.install_dir,
            local.join("Microsoft").join("Windows").join("Fonts")
        );
        assert!(locations.scan_dirs.contains(&locations.install_dir));
        let custom = windows_locations(Some(r"D:\Win"), local);
        assert_eq!(custom.scan_dirs[0], Path::new(r"D:\Win").join("Fonts"));
    }

    #[test]
    fn linux_locations_use_xdg_data_home_or_fall_back() {
        let home = Path::new("/home/me");
        let fallback = linux_locations(home, None);
        assert_eq!(fallback.install_dir, home.join(".local/share/fonts"));
        assert!(fallback.scan_dirs.contains(&home.join(".fonts")));
        assert!(fallback.scan_dirs.contains(&fallback.install_dir));
        let xdg = linux_locations(home, Some("/data"));
        assert_eq!(xdg.install_dir, Path::new("/data").join("fonts"));
        assert_eq!(
            linux_locations(home, Some("")).install_dir,
            fallback.install_dir
        );
    }

    #[test]
    fn macos_locations_install_into_library_fonts() {
        let locations = macos_locations(Path::new("/Users/me"));
        assert_eq!(locations.install_dir, Path::new("/Users/me/Library/Fonts"));
        assert_eq!(locations.scan_dirs.len(), 3);
        assert!(locations.scan_dirs.contains(&locations.install_dir));
    }

    #[test]
    fn windows_kind_suffix_follows_the_extension() {
        assert_eq!(windows_kind_suffix(Path::new("a.otf")), "(OpenType)");
        assert_eq!(windows_kind_suffix(Path::new("a.OTF")), "(OpenType)");
        assert_eq!(windows_kind_suffix(Path::new("a.ttf")), "(TrueType)");
    }
}
