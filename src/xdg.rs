//! XDG base directories.

use std::ffi::OsString;
use std::path::PathBuf;

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> PathBuf {
    base_dir(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
        ".config",
    )
}

/// `$XDG_CACHE_HOME`, else `~/.cache`.
pub fn cache_home() -> PathBuf {
    base_dir(
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("HOME"),
        ".cache",
    )
}

/// The spec says to ignore a relative (or empty) XDG path.
fn base_dir(xdg: Option<OsString>, home: Option<OsString>, home_subdir: &str) -> PathBuf {
    match xdg.map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir,
        _ => home
            .filter(|h| !h.is_empty())
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
            .join(home_subdir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(xdg: Option<&str>, home: Option<&str>) -> PathBuf {
        base_dir(xdg.map(Into::into), home.map(Into::into), ".config")
    }

    #[test]
    fn test_xdg_wins_over_home() {
        assert_eq!(dir(Some("/x"), Some("/h")), PathBuf::from("/x"));
    }

    #[test]
    fn test_unset_empty_or_relative_xdg_falls_back_to_home() {
        for xdg in [None, Some(""), Some("rel/dir")] {
            assert_eq!(dir(xdg, Some("/h")), PathBuf::from("/h/.config"), "{xdg:?}");
        }
    }

    #[test]
    fn test_no_home() {
        assert_eq!(dir(None, None), PathBuf::from("/tmp/.config"));
        assert_eq!(dir(None, Some("")), PathBuf::from("/tmp/.config"));
    }
}
