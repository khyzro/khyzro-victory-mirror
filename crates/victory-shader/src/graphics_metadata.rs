//! Vertex input and render-target declarations from a serialized graphics pipeline.
use std::ffi::CStr;

pub struct InputElement<'a> {
    pub name: &'a CStr,
    pub semantic_index: u32,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub classification: u32,
    pub step: u32,
}

pub struct GraphicsMetadata<'a> {
    pub target_formats: &'a [u8],
    pub depth_format: u8,
    pub topology: u8,
    pub sample_mask: u32,
    pub inputs: Vec<InputElement<'a>>,
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

impl<'a> GraphicsMetadata<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if word(data, 4)? != 0x1000 {
            return None;
        }
        let formats = data.get(0x10..0x18)?;
        let (target_formats, unused) = formats.split_at_checked(*data.get(0x25)? as usize)?;
        if unused.iter().any(|&f| f != 0) {
            return None;
        }
        let count = word(data, 0x4c)? as usize;
        if count > 32 {
            return None;
        }
        let mut at = 0x50;
        let mut inputs = Vec::with_capacity(count);
        for _ in 0..count {
            let len = word(data, at)? as usize;
            at += 4;
            let end = at.checked_add(len)?;
            let name = CStr::from_bytes_with_nul(data.get(at..end)?).ok()?;
            if name.is_empty() {
                return None;
            }
            at = end;
            let fields = data.get(at..at.checked_add(24)?)?;
            inputs.push(InputElement {
                name,
                semantic_index: word(fields, 0)?,
                format: word(fields, 4)?,
                slot: word(fields, 8)?,
                offset: word(fields, 12)?,
                classification: word(fields, 16)?,
                step: word(fields, 20)?,
            });
            at += 24;
        }
        if (at + 3) & !3 != data.len() {
            return None;
        }
        Some(Self {
            target_formats,
            depth_format: data[0x24],
            topology: data[0x26] & 15,
            sample_mask: word(data, 0x1c)?,
            inputs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncated_or_inconsistent_declarations_are_rejected() {
        let mut d = vec![0; 80];
        d[4..8].copy_from_slice(&0x1000u32.to_le_bytes());
        assert!(GraphicsMetadata::parse(&d).is_some());
        d[0x10] = 28;
        assert!(GraphicsMetadata::parse(&d).is_none());
        d[0x25] = 1;
        d[0x4c] = 1;
        d.extend_from_slice(&2u32.to_le_bytes());
        d.extend_from_slice(b"x\0");
        d.extend_from_slice(&[0; 26]);
        assert_eq!(
            GraphicsMetadata::parse(&d).unwrap().inputs[0]
                .name
                .to_bytes(),
            b"x"
        );
        assert!(GraphicsMetadata::parse(&d[..d.len() - 4]).is_none());
        d[85] = b'y';
        assert!(GraphicsMetadata::parse(&d).is_none());
    }
}
