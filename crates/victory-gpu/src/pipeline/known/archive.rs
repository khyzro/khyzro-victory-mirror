//! Compute recipes from the locally inflated `PS\0\x09` archive.

use std::io::{self, ErrorKind, Write};
use std::path::Path;
use victory_shader::{FourCC, dxbc, native};

use super::super::{make::Pending, shader};
use super::{Book, PIPELINES, SHADERS};

const HEADER: usize = 0x80;
const GRAPHICS_RECORD: usize = 0x70;
const COMPUTE_RECORD: usize = 0x18;
const INDEX_ENTRY: usize = 8;

struct Archive<'a> {
    graphics: usize,
    compute: &'a [[u8; COMPUTE_RECORD]],
    metadata_index: &'a [u8],
    code_index: &'a [u8],
    metadata: &'a [u8],
    code: &'a [u8],
}

fn word(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk::<4>()?) as usize)
}

impl<'a> Archive<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        if !bytes.starts_with(b"PS\0\x09") {
            return None;
        }
        let header = bytes.get(0x50..0x68)?;
        let [
            Some(graphics),
            Some(compute),
            Some(meta_entries),
            Some(code_entries),
            Some(meta_len),
            Some(code_len),
        ] = std::array::from_fn(|index| word(header, index * 4))
        else {
            return None;
        };
        let (_, after_graphics) = bytes
            .get(HEADER..)?
            .split_at_checked(graphics.checked_mul(GRAPHICS_RECORD)?)?;
        let (compute, body) =
            after_graphics.split_at_checked(compute.checked_mul(COMPUTE_RECORD)?)?;
        let (metadata_index, body) =
            body.split_at_checked(meta_entries.checked_mul(INDEX_ENTRY)?)?;
        let (code_index, body) = body.split_at_checked(code_entries.checked_mul(INDEX_ENTRY)?)?;
        let (metadata, code) = body.split_at_checked(meta_len)?;
        (code.len() == code_len).then_some(Self {
            graphics,
            compute: compute.as_chunks::<COMPUTE_RECORD>().0,
            metadata_index,
            code_index,
            metadata,
            code,
        })
    }

    fn compute_container(&self, row: &[u8; COMPUTE_RECORD]) -> Option<Vec<u8>> {
        let meta = |at| object(self.metadata_index, self.metadata, word(row, at)?);
        let parts = [
            meta(8)?,
            meta(12)?,
            object(self.code_index, self.code, word(row, 16)?)?,
            meta(20)?,
        ];
        let [packet, packet_meta, code, metadata] = parts;
        if packet.len() != 28
            || packet_meta.len() != 20
            || !(4..=4 * 1024 * 1024).contains(&code.len())
            || code.len() % 4 != 0
            || !(24..=128 * 1024).contains(&metadata.len())
            || word(metadata, 0)? != 0x403
            || word(metadata, 4)? != metadata.len() - 20
        {
            return None;
        }
        let mut part = vec![0; 80];
        part[..4].copy_from_slice(b"FSPX");
        part[4..8].copy_from_slice(&1u32.to_le_bytes());
        part[8..12].copy_from_slice(&4u32.to_le_bytes());
        for (index, (kind, bytes)) in [0u32, 1, 6, 7].into_iter().zip(parts).enumerate() {
            let offset = part.len() as u32;
            let entry = 16 + index * 16;
            part[entry..entry + 4].copy_from_slice(&kind.to_le_bytes());
            part[entry + 4..entry + 8].copy_from_slice(&offset.to_le_bytes());
            part[entry + 8..entry + 12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            part.extend_from_slice(bytes);
        }
        let size = part.len() as u32;
        part[12..16].copy_from_slice(&size.to_le_bytes());
        let native::StageIo::Cs(state) = native::fspx_program(&part).ok()?.io else {
            return None;
        };
        let threads = state.threads.into_iter().try_fold(1u32, u32::checked_mul)?;
        (1..=1024)
            .contains(&threads)
            .then(|| dxbc::build(&[(FourCC::ACCC, &part)]))
    }
}

fn object<'a>(index: &[u8], contents: &'a [u8], number: usize) -> Option<&'a [u8]> {
    let entry = index
        .get(number.checked_mul(INDEX_ENTRY)?..)?
        .first_chunk::<INDEX_ENTRY>()?;
    contents.get(word(entry, 0)?..)?.get(..word(entry, 4)?)
}

/// Archive records and the number of new compute recipes accepted by the book.
pub struct ArchiveImport {
    pub graphics: usize,
    pub compute: usize,
    pub decoded: usize,
    pub added: usize,
}

/// Add compute PSOs with complete shader metadata. Graphics recipes are supplied
/// by the runtime book until their archive state can also be decoded.
pub fn import_compute_archive(dir: &Path, source: &Path) -> io::Result<ArchiveImport> {
    let bytes = std::fs::read(source)?;
    let archive = Archive::parse(&bytes).ok_or_else(|| {
        io::Error::new(
            ErrorKind::InvalidData,
            "invalid PSO archive header or region sizes",
        )
    })?;
    let mut book = Book::open(dir.into())?;
    let mut decoded = 0;
    for row in archive.compute {
        let Some(code) = archive.compute_container(row) else {
            continue;
        };
        decoded += 1;
        let shaders = [shader("compute", &code)];
        let pending = Pending::new(shaders.to_vec(), None);
        book.record(pending.key(), &shaders, None);
    }
    if book.added > 0 {
        for (file, bytes) in [SHADERS, PIPELINES].into_iter().zip(&book.new) {
            std::fs::OpenOptions::new().create(true).append(true).open(dir.join(file))?.write_all(bytes)?;
        }
    }
    Ok(ArchiveImport {
        graphics: archive.graphics,
        compute: archive.compute.len(),
        decoded,
        added: book.added,
    })
}
