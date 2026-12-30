//! Optional self-contained data directory for the portable distribution.

#[cfg(any(test, not(debug_assertions)))]
use std::fs;
#[cfg(any(test, not(debug_assertions)))]
use std::path::{Path, PathBuf};

#[cfg(any(test, not(debug_assertions)))]
pub const MARKER_FILE: &str = "portable.txt";
#[cfg(any(test, not(debug_assertions)))]
const DATA_DIR: &str = "data";

/// Returns `<exe_dir>/data` when the portable marker is present and writable.
/// The installer and ordinary development builds have no marker and use the
/// normal per-user application directories.
#[must_use]
#[cfg(not(debug_assertions))]
pub fn data_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    data_dir_for_exe(&exe)
}

/// Returns whether the running executable sits next to the portable marker.
/// Unlike [`data_dir`], this has no side effects and does not create folders.
#[must_use]
#[cfg(not(debug_assertions))]
pub fn is_portable() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|root| root.join(MARKER_FILE).is_file()))
        .unwrap_or(false)
}

#[cfg(any(test, not(debug_assertions)))]
fn data_dir_for_exe(exe: &Path) -> Option<PathBuf> {
    let root = exe.parent()?;
    if !root.join(MARKER_FILE).is_file() {
        return None;
    }
    let data = root.join(DATA_DIR);
    fs::create_dir_all(&data).ok()?;
    let probe = data.join(format!(".write-test-{}", std::process::id()));
    fs::write(&probe, b"").ok()?;
    let _ = fs::remove_file(&probe);
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("portable-test-{name}-{}", std::process::id()))
    }

    #[test]
    fn local_data_requires_the_marker_and_is_writable() -> Result<(), String> {
        let root = test_root("enabled");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        fs::write(root.join(MARKER_FILE), b"portable").map_err(|error| error.to_string())?;

        let data = data_dir_for_exe(&root.join("tiny-dictate.exe"));
        assert_eq!(data, Some(root.join(DATA_DIR)));
        assert!(root.join(DATA_DIR).is_dir());
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn without_the_marker_normal_paths_are_used() -> Result<(), String> {
        let root = test_root("disabled");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;

        assert_eq!(data_dir_for_exe(&root.join("tiny-dictate.exe")), None);
        assert!(!root.join(DATA_DIR).exists());
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
