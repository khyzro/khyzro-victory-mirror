//! Supplemental descriptor heap inputs and structured strides recovered from the
//! original compute reflection. The serialized program omits both types of data.
use crate::native::{ResourceType, RootParam, RootType, UsedResource};
use std::{collections::BTreeMap, sync::OnceLock};

pub const FILE: &str = "serialized-compute-views-v1.bin";
pub const MAGIC: &[u8; 8] = b"VFXVIEW1";
const RECORD: usize = 52;

#[derive(Default)]
struct Bindings {
    heaps: Vec<RootParam>,
    views: Vec<UsedResource>,
}

struct Index {
    records: BTreeMap<[u8; 32], Bindings>,
    fingerprint: [u8; 32],
}
static INDEX: OnceLock<Index> = OnceLock::new();

fn decode(bytes: &[u8]) -> Option<Index> {
    let body = bytes.strip_prefix(MAGIC)?;
    if body.len() > 8 * 1024 * 1024 || !body.len().is_multiple_of(RECORD) {
        return None;
    }
    let mut records = BTreeMap::<[u8; 32], Bindings>::new();
    for row in body.chunks_exact(RECORD) {
        let entries = records.entry(row[..32].try_into().ok()?).or_default();
        let (tag, user_data, slot, root, dwords) = (row[32], row[33], row[34], row[35], row[48]);
        let word = |i| u32::from_le_bytes(row[i..i + 4].try_into().unwrap());
        let (table_offset_dwords, register, stride) = (word(36), word(40), word(44));
        if user_data >= 32 || row[49..] != [0, 0, 0] {
            return None;
        }
        if matches!(tag, 5 | 6) {
            let kind = if tag == 5 {
                RootType::ResourceHeap
            } else {
                RootType::SamplerHeap
            };
            if root != tag
                || table_offset_dwords != 0
                || register != 0
                || stride != 0
                || dwords != 1
                || entries
                    .heaps
                    .iter()
                    .any(|p| p.root == kind || p.user_data == user_data)
            {
                return None;
            }
            entries.heaps.push(RootParam {
                root: kind,
                table_offset_dwords,
                sgprs: 1,
                base_register: register,
                user_data,
                slot,
            });
        } else {
            let kind = match tag {
                0 => ResourceType::Srv,
                3 => ResourceType::Uav,
                _ => return None,
            };
            let root = match root {
                1 => RootType::Descriptor,
                3 => RootType::Table,
                _ => return None,
            };
            if stride == 0 || dwords != 4 {
                return None;
            }
            let view = UsedResource {
                kind,
                root,
                user_data,
                slot,
                table_offset_dwords,
                lower_bound: register,
                dwords,
                stride,
            };
            if entries
                .views
                .iter()
                .any(|other| UsedResource { stride, ..*other } == view)
            {
                return None;
            }
            entries.views.push(view);
        }
    }
    Some(Index {
        records,
        fingerprint: *blake3::hash(bytes).as_bytes(),
    })
}

pub fn install(bytes: &[u8]) -> Option<usize> {
    let index = decode(bytes)?;
    let count = index.records.len();
    if let Err(other) = INDEX.set(index)
        && INDEX.get()?.fingerprint != other.fingerprint
    {
        return None;
    }
    Some(count)
}

pub fn index_hash() -> Option<&'static [u8; 32]> {
    Some(&INDEX.get()?.fingerprint)
}

pub(super) fn supplement(
    code: &[u8],
    meta: &[u8],
    users: u8,
    layout: &mut Vec<RootParam>,
    used: &mut [UsedResource],
) {
    let Some(index) = INDEX.get() else { return };
    let fingerprint = crate::reflected_constants::fingerprint(code, meta);
    let Some(entries) = index.records.get(&fingerprint) else {
        return;
    };
    entries.apply(users, layout, used);
}

impl Bindings {
    fn apply(&self, users: u8, layout: &mut Vec<RootParam>, used: &mut [UsedResource]) {
        for heap in &self.heaps {
            let reg = u32::from(heap.user_data);
            if heap.user_data < users
                && !layout.iter().any(|p| {
                    let first = u32::from(p.user_data);
                    (first..first + p.sgprs).contains(&reg) || p.root == heap.root
                })
            {
                layout.push(*heap);
            }
        }
        for view in used {
            if view.stride == 0
                && let Some(source) = self
                    .views
                    .iter()
                    .find(|s| UsedResource { stride: 0, ..**s } == *view)
            {
                view.stride = source.stride;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplements_only_a_free_heap_input_and_the_same_view() {
        let mut first = [0u8; RECORD];
        first[32..36].copy_from_slice(&[5, 5, 0, 5]);
        first[48] = 1;
        let mut second = [0u8; RECORD];
        second[32..36].copy_from_slice(&[0, 1, 2, 3]);
        second[36..40].copy_from_slice(&8u32.to_le_bytes());
        second[40..44].copy_from_slice(&27u32.to_le_bytes());
        second[44..48].copy_from_slice(&24u32.to_le_bytes());
        second[48] = 4;
        let mut file = MAGIC.to_vec();
        file.extend(first);
        file.extend(second);
        let decoded = decode(&file).unwrap();
        let entries = &decoded.records[&[0; 32]];
        let base = UsedResource {
            stride: 0,
            ..entries.views[0]
        };
        let mut views = [
            base,
            UsedResource {
                table_offset_dwords: 9,
                ..base
            },
            UsedResource { stride: 32, ..base },
            UsedResource {
                kind: ResourceType::Uav,
                ..base
            },
        ];
        let mut layout = vec![RootParam {
            root: RootType::Constants,
            user_data: 4,
            sgprs: 2,
            slot: 0,
            base_register: 0,
            table_offset_dwords: 0,
        }];
        entries.apply(8, &mut layout, &mut views);
        assert_eq!(
            layout.len(),
            1,
            "the heap may not overlap an existing input"
        );
        assert_eq!(views.map(|v| v.stride), [24, 0, 32, 0]);
        layout.clear();
        entries.apply(5, &mut layout, &mut []);
        assert!(layout.is_empty(), "s5 is a system register");
        entries.apply(6, &mut layout, &mut []);
        assert_eq!(layout, entries.heaps);
        file.extend(first);
        assert!(decode(&file).is_none(), "duplicate heap");
        assert!(decode(&file[..file.len() - 1]).is_none(), "truncated row");
    }
}
