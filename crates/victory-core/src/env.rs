//! Environment names owned by this fork, with the original names as fallbacks.
//! Unregistered names are read as-is. The allocator can query the index before
//! the first allocation because it is static.

use std::env::VarError;
use std::ffi::{OsStr, OsString};

include!(concat!(env!("OUT_DIR"), "/khyzro_env.rs"));

/// Returns (canonical, legacy) for either registered spelling.
pub fn names(key: &str) -> Option<(&'static str, &'static str)> {
    let index = NAMES.binary_search_by_key(&key, |&(key, _, _)| key).ok()?;
    let (_, canonical, legacy) = NAMES[index];
    Some((canonical, legacy))
}

fn read<T>(key: &OsStr, get: impl Fn(&OsStr) -> Option<T>) -> Option<T> {
    if let Some((canonical, legacy)) = key.to_str().and_then(names) {
        get(OsStr::new(canonical)).or_else(|| get(OsStr::new(legacy)))
    } else {
        get(key)
    }
}

/// Like `std::env::var_os`, with canonical spelling preferred even if empty.
pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    read(key.as_ref(), |key| std::env::var_os(key))
}

pub fn var(key: impl AsRef<OsStr>) -> Result<String, VarError> {
    var_os(key).ok_or(VarError::NotPresent)?.into_string().map_err(VarError::NotUnicode)
}

/// The name supplying a value, for diagnostics that identify the source.
pub fn selected_name(key: &str) -> Option<&str> {
    if let Some((canonical, legacy)) = names(key) {
        [canonical, legacy].into_iter().find(|name| std::env::var_os(name).is_some())
    } else {
        std::env::var_os(key).map(|_| key)
    }
}

/// Updates the canonical spelling when the app normalizes a startup setting.
///
/// # Safety
/// The caller must meet the same requirements as `std::env::set_var`.
pub unsafe fn set_var(key: &str, value: impl AsRef<OsStr>) {
    let name = names(key).map_or(key, |(canonical, _)| canonical);
    unsafe { std::env::set_var(name, value) };
}

/// Removes both spellings when consuming a one-shot setting.
///
/// # Safety
/// The caller must meet the same requirements as `std::env::remove_var`.
pub unsafe fn remove_var(key: &str) {
    if let Some((canonical, legacy)) = names(key) {
        unsafe { std::env::remove_var(canonical) };
        unsafe { std::env::remove_var(legacy) };
    } else {
        unsafe { std::env::remove_var(key) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_empty_and_zero_override_legacy() {
        for new_value in ["", "0"] {
            let read_key = |key: &OsStr| match key.to_str() {
                Some("KHYZRO_GUEST_VRS") => Some(new_value),
                Some("VICTORY_NATIVE60_GUEST_VRS") => Some("1"),
                _ => None,
            };
            assert_eq!(read(OsStr::new("VICTORY_NATIVE60_GUEST_VRS"), read_key), Some(new_value));
        }
    }

    #[test]
    fn legacy_only_unset_and_upstream_pass_through() {
        let get = |key: &OsStr| match key.to_str() {
            Some("VICTORY_NATIVE60_DEFER_CARD_TRIM") => Some("1"),
            Some("VICTORY_GAME_DIR") => Some("game"),
            _ => None,
        };
        assert_eq!(read(OsStr::new("KHYZRO_DEFER_CARD_TRIM"), get), Some("1"));
        assert_eq!(read(OsStr::new("VICTORY_WATCH_VIEW_PROTECTION"), get), None);
        assert_eq!(read(OsStr::new("VICTORY_GAME_DIR"), get), Some("game"));
    }
}
