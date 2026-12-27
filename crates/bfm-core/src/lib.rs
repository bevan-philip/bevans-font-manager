//! The font library: everything except the user interface.
//!
//! The desktop app drives these modules; tests drive them without a window.

pub mod backup;
pub mod db;
pub mod fontparse;
pub mod ids;
pub mod install;
pub mod library;
pub mod sfnt;
pub mod sparse;
pub mod sysfonts;

pub use age::secrecy::SecretString;
pub use ids::{CancelToken, Cancelled, FontFileId, FontId};
