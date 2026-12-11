use std::collections::BTreeMap;
use std::sync::LazyLock;

pub(crate) fn aliases() -> impl Iterator<Item = (&'static str, &'static str)> {
    include_str!(env!("KHYZRO_ENV_REGISTRY"))
        .lines()
        .filter_map(|line| line.split_once('\t'))
}

static CANONICAL: LazyLock<BTreeMap<&str, &str>> = LazyLock::new(|| aliases().collect());
static LEGACY: LazyLock<BTreeMap<&str, &str>> =
    LazyLock::new(|| aliases().map(|(old, new)| (new, old)).collect());

pub(crate) fn canonical(key: &str) -> &str {
    CANONICAL.get(key).copied().unwrap_or(key)
}

pub(crate) fn legacy(key: &str) -> &str {
    LEGACY.get(key).copied().unwrap_or(key)
}

pub(crate) fn is_setting(key: &str) -> bool {
    (key.starts_with("KHYZRO_") || key.starts_with("VICTORY_"))
        && key
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

pub(crate) fn canonicalize(
    settings: impl IntoIterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let mut canonical_settings = BTreeMap::new();
    for (key, value) in settings {
        let name = canonical(&key);
        if name == key {
            canonical_settings.insert(key, value);
        } else {
            canonical_settings.entry(name.to_owned()).or_insert(value);
        }
    }
    canonical_settings
}

#[cfg(test)]
mod tests {
    use super::{aliases, canonical, canonicalize, legacy};

    #[test]
    fn canonical_value_wins_in_both_input_orders() {
        let (old, new) = aliases()
            .find(|(key, _)| key.starts_with("VICTORY_"))
            .expect("the launcher shares the runtime alias registry");
        let old_pair = (old.to_owned(), "legacy".to_owned());
        let new_pair = (new.to_owned(), "canonical".to_owned());
        assert_eq!(canonical(old), new);
        assert_eq!(legacy(new), old);
        for input in [
            [old_pair.clone(), new_pair.clone()],
            [new_pair.clone(), old_pair.clone()],
        ] {
            let settings = canonicalize(input);
            assert_eq!(settings.len(), 1);
            assert_eq!(settings.get(new).map(String::as_str), Some("canonical"));
            assert!(!settings.contains_key(old));
        }
        assert_eq!(canonical("VICTORY_UNKNOWN_UPSTREAM_KEY"), "VICTORY_UNKNOWN_UPSTREAM_KEY");
    }
}
