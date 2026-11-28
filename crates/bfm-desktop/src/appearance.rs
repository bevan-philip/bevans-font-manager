//! Light and dark mode. The choice is kept in a one-line file in the user's
//! configuration directory, not in the library: the library schema is shared
//! with the Go app and stays unchanged.

use std::ffi::OsString;
use std::path::PathBuf;

use gpui_kit::WindowAppearance;
use gpui_kit::component::ThemeMode;

const APP_DIR: &str = "bevans-font-manager";
const FILE_NAME: &str = "appearance";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Appearance {
    /// Follow the operating system, including when it changes.
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        }
    }

    /// Unknown text, as from a newer version, reads as the default.
    pub fn parse(text: &str) -> Appearance {
        match text.trim() {
            "light" => Appearance::Light,
            "dark" => Appearance::Dark,
            _ => Appearance::System,
        }
    }

    /// The theme to show, given the system's current appearance.
    pub fn mode(self, system: WindowAppearance) -> ThemeMode {
        match self {
            Appearance::System => system.into(),
            Appearance::Light => ThemeMode::Light,
            Appearance::Dark => ThemeMode::Dark,
        }
    }
}

/// Where the choice is kept: `%APPDATA%` on Windows, `Library/Application
/// Support` on macOS, `$XDG_CONFIG_HOME` or `~/.config` elsewhere. `var`
/// reads an environment variable.
pub fn settings_file(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let non_empty = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(target_os = "windows") {
        non_empty("APPDATA")?
    } else if cfg!(target_os = "macos") {
        non_empty("HOME")?.join("Library/Application Support")
    } else {
        non_empty("XDG_CONFIG_HOME").or_else(|| Some(non_empty("HOME")?.join(".config")))?
    };
    Some(base.join(APP_DIR).join(FILE_NAME))
}

/// Where appearance is read from and saved to. `None` keeps the choice for
/// this run only, which is what tests use.
#[derive(Debug, Clone, Default)]
pub struct Store(Option<PathBuf>);

impl Store {
    pub fn at(path: PathBuf) -> Store {
        Store(Some(path))
    }

    pub fn system() -> Store {
        Store(settings_file(|name| std::env::var_os(name)))
    }

    /// A missing or unreadable file means the default.
    pub fn load(&self) -> Appearance {
        self.0
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| Appearance::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self, appearance: Appearance) -> std::io::Result<()> {
        let Some(path) = self.0.as_deref() else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, format!("{}\n", appearance.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn round_trips_through_text() {
        for appearance in Appearance::ALL {
            assert_eq!(Appearance::parse(appearance.as_str()), appearance);
        }
        assert_eq!(Appearance::parse("dark\n"), Appearance::Dark);
        assert_eq!(Appearance::parse("sepia"), Appearance::System);
    }

    #[test]
    fn system_follows_the_window() {
        assert_eq!(
            Appearance::System.mode(WindowAppearance::Dark),
            ThemeMode::Dark
        );
        assert_eq!(
            Appearance::System.mode(WindowAppearance::Light),
            ThemeMode::Light
        );
        assert_eq!(
            Appearance::Light.mode(WindowAppearance::Dark),
            ThemeMode::Light
        );
        assert_eq!(
            Appearance::Dark.mode(WindowAppearance::Light),
            ThemeMode::Dark
        );
    }

    #[test]
    fn settings_file_needs_a_base_directory() {
        assert_eq!(settings_file(|_| None), None);
        assert_eq!(settings_file(|_| Some(OsString::new())), None);
        let path = settings_file(|_| Some(OsString::from("base"))).unwrap();
        assert!(path.starts_with("base"));
        assert!(path.ends_with(Path::new(APP_DIR).join(FILE_NAME)));
    }

    #[test]
    fn store_saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("nested").join(FILE_NAME));
        assert_eq!(store.load(), Appearance::System);
        store.save(Appearance::Dark).unwrap();
        assert_eq!(store.load(), Appearance::Dark);
        assert_eq!(Store::default().load(), Appearance::System);
        Store::default().save(Appearance::Light).unwrap();
    }
}
