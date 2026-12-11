//! Optional root-constant widths recovered from the matching original compute
//! shader's compiler reflection. Entries are keyed by both native code and metadata.
use std::collections::BTreeMap;
use std::sync::OnceLock;

type Key = ([u8; 32], u8, u8, u32);
type Table = BTreeMap<Key, u8>;
struct Index {
    table: Table,
    fingerprint: [u8; 32],
}
static LAYOUTS: OnceLock<Index> = OnceLock::new();
pub const FILE: &str = "serialized-compute-constants-v1.bin";
pub const MAGIC: &[u8; 8] = b"VFXROOT1";

pub fn fingerprint(code: &[u8], metadata: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&(code.len() as u64).to_le_bytes());
    h.update(code);
    h.update(metadata);
    *h.finalize().as_bytes()
}

fn decode(bytes: &[u8]) -> Option<Table> {
    let body = bytes.strip_prefix(MAGIC)?;
    if body.len() > 8 * 1024 * 1024 || body.len() % 40 != 0 {
        return None;
    }
    let mut result = Table::new();
    for item in body.chunks_exact(40) {
        let hash = item[..32].try_into().ok()?;
        let (slot, first, count) = (item[32], item[33], item[34]);
        let register = u32::from_le_bytes(item[36..].try_into().ok()?);
        if item[35] != 0 || count == 0 || first.checked_add(count)? > 32 {
            return None;
        }
        if result
            .insert((hash, slot, first, register), count)
            .is_some()
        {
            return None;
        }
    }
    Some(result)
}

pub fn install(bytes: &[u8]) -> Option<usize> {
    let table = decode(bytes)?;
    let count = table.len();
    let index = Index {
        table,
        fingerprint: *blake3::hash(bytes).as_bytes(),
    };
    if let Err(other) = LAYOUTS.set(index) {
        if LAYOUTS.get()?.fingerprint != other.fingerprint {
            return None;
        }
    }
    Some(count)
}

pub fn index_hash() -> Option<&'static [u8; 32]> {
    Some(&LAYOUTS.get()?.fingerprint)
}

pub fn cache_salt(container: &[u8]) -> Option<&'static [u8; 32]> {
    let hash = index_hash()?;
    crate::Container::parse(container).ok()?.part(crate::FourCC::ACCC)?;
    Some(hash)
}

pub(super) fn width(
    code: &[u8],
    metadata: &[u8],
    slot: u8,
    first: u8,
    register: u32,
) -> Option<u8> {
    LAYOUTS
        .get()?
        .table
        .get(&(fingerprint(code, metadata), slot, first, register))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_records_bind_exact_shader_and_register() {
        let hash = fingerprint(&[1, 2], &[3]);
        assert_ne!(hash, fingerprint(&[1], &[2, 3]));
        let mut data = MAGIC.to_vec();
        data.extend(hash);
        data.extend([1, 5, 4, 0]);
        data.extend(502u32.to_le_bytes());
        let layouts = decode(&data).unwrap();
        assert_eq!(layouts.get(&(hash, 1, 5, 502)), Some(&4));
        assert_eq!(layouts.get(&(hash, 1, 6, 502)), None);
        assert!(decode(&data[..data.len() - 1]).is_none());
        let mut duplicate = data.clone();
        duplicate.extend(&data[8..]);
        assert!(decode(&duplicate).is_none());
        data[8 + 34] = 30;
        assert!(decode(&data).is_none());
    }
}
