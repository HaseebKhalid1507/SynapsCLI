//! Plugins disabled for one daemon launch: `synaps daemon --disable-plugin NAME`.
//!
//! For the life of that daemon process a named plugin is treated as if it
//! were listed in the `disabled_plugins` config key. Discovery skips it,
//! `daemon reload-extension` refuses it, and its skills and commands are not
//! registered. A `daemon reload` keeps the list, because the successor runs
//! with the same argv.
//!
//! Only the command line that starts the daemon sets the list. Nothing is
//! written to the config, and no socket frame or session can set or clear it.
//! A later launch without the flag loads the plugin as before. It only removes
//! plugins: it grants nothing and skips no other check.

use std::sync::RwLock;

static NAMES: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// `--disable-plugin` values: a plugin directory name, as `/extensions`
/// lists it.
pub fn parse_name(name: &str) -> Result<String, String> {
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        || name.trim() != name
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control);
    if bad {
        return Err(format!("'{}' is not a plugin name (give the plugin's directory name)", name.escape_debug()));
    }
    Ok(name.to_string())
}

/// Set this process's list (the daemon does this once, before it boots).
/// Duplicates are dropped; order is kept.
pub fn set(names: &[String]) {
    let mut list: Vec<String> = Vec::with_capacity(names.len());
    for n in names {
        if !list.contains(n) {
            list.push(n.clone());
        }
    }
    *NAMES.write().unwrap_or_else(std::sync::PoisonError::into_inner) = list;
}

/// The plugins disabled for this launch (empty unless set).
pub fn names() -> Vec<String> {
    NAMES.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Whether `name` is disabled for this launch.
pub fn contains(name: &str) -> bool {
    NAMES.read().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|n| n == name)
}

/// The configured `disabled_plugins` plus this launch's list.
pub fn merged(configured: &[String]) -> Vec<String> {
    merged_with(configured, &names())
}

/// Also used by an attached client with the list from the daemon's Pong.
pub(crate) fn merged_with(configured: &[String], launch: &[String]) -> Vec<String> {
    let mut all = configured.to_vec();
    for n in launch {
        if !all.contains(n) {
            all.push(n.clone());
        }
    }
    all
}

/// Tests: set the list and restore the previous one on drop. Tests that use
/// it share the `synaps_base_dir` serial key.
#[cfg(test)]
pub(crate) struct LaunchDisabledForTest(Vec<String>);

#[cfg(test)]
impl LaunchDisabledForTest {
    pub(crate) fn set(names: &[&str]) -> Self {
        let old = names_owned();
        set(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        Self(old)
    }
}

#[cfg(test)]
fn names_owned() -> Vec<String> {
    names()
}

#[cfg(test)]
impl Drop for LaunchDisabledForTest {
    fn drop(&mut self) {
        set(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_name_takes_directory_names_only() {
        for ok in ["policy-guard", "com.example.notes", "backup-manager", "a_b"] {
            assert_eq!(parse_name(ok).as_deref(), Ok(ok));
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "plugin:skill", " guard", "guard ", "a\nb"] {
            assert!(parse_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    #[serial_test::serial(synaps_base_dir)]
    fn the_list_is_empty_by_default_and_merges_with_the_config() {
        let _clear = LaunchDisabledForTest::set(&[]);
        assert!(names().is_empty());
        assert!(!contains("guard"));
        assert_eq!(merged(&["a".into()]), vec!["a".to_string()]);
        {
            let _on = LaunchDisabledForTest::set(&["guard", "guard", "b"]);
            assert_eq!(names(), vec!["guard".to_string(), "b".to_string()]);
            assert!(contains("guard") && contains("b") && !contains("a"));
            assert_eq!(merged(&["a".into(), "b".into()]), vec!["a".to_string(), "b".to_string(), "guard".to_string()]);
        }
        assert!(names().is_empty(), "the guard restores the list");
    }
}
