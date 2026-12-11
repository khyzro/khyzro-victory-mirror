//! Opt-in receipts for named temporal passes and ACCC/FSPX direct dispatches.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use victory_shader::{Container, FourCC};

pub(super) struct Observed {
    pass: &'static str,
    first: AtomicBool,
}

pub(super) fn observe(stage: &str, bytes: &[u8]) -> Option<Observed> {
    static ON: OnceLock<bool> = OnceLock::new();
    if stage != "compute"
        || !*ON.get_or_init(|| victory_core::env::var_os("VICTORY_UPSCALE_TRACE").is_some_and(|v| v == "1"))
    {
        return None;
    }
    Some(Observed {
        pass: classify(bytes)?,
        first: AtomicBool::new(false),
    })
}

fn classify(bytes: &[u8]) -> Option<&'static str> {
    let container = Container::parse(bytes).ok()?;
    if container.part(FourCC::DXIL).is_none()
        && container.part(FourCC::ACCC).is_some_and(|part| part.data.starts_with(b"FSPX"))
    {
        return Some("FSPX");
    }
    // Keep the named scene-color utility separate. It can run in frames
    // that also use FidelityFX, as can the other title postprocessing passes.
    [
        "TAA2U_CS_TAA2_Resolve",
        "TAA2_CS_TAA2_Resolve",
        "TAA2_CS_TAA2_Sharpen",
        "TemporalAA_CS_ApplyTemporalAA",
        "TemporalAA_CS_Sharpen",
        "TAA_Utilities_CS_SceneColorTemporalResolve",
    ]
    .into_iter()
    .find(|name| bytes.windows(name.len()).any(|window| window == name.as_bytes()))
}

impl Observed {
    pub(super) fn recorded(&self, hash: &str, groups: [u32; 3]) {
        if groups.contains(&0)
            || self.first.load(Ordering::Relaxed)
            || self.first.swap(true, Ordering::Relaxed)
        {
            return;
        }
        tracing::info!(
            pass = self.pass,
            %hash,
            frame = crate::frame::current(),
            ?groups,
            "temporal or upscale direct dispatch recorded"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::classify;

    fn container(kind: [u8; 4], bytes: &[u8]) -> Vec<u8> {
        let mut data = vec![0; 44];
        data[..4].copy_from_slice(b"DXBC");
        data[24..28].copy_from_slice(&((44 + bytes.len()) as u32).to_le_bytes());
        data[28..32].copy_from_slice(&1u32.to_le_bytes());
        data[32..36].copy_from_slice(&36u32.to_le_bytes());
        data[36..40].copy_from_slice(&kind);
        data[40..44].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        data.extend_from_slice(bytes);
        data
    }

    #[test]
    fn classifies_fspx_parts_and_specific_title_passes() {
        assert_eq!(classify(&container(*b"ACCC", b"FSPX")), Some("FSPX"));
        assert_eq!(classify(&container(*b"DXIL", b"FSPX")), None);
        assert_eq!(classify(&container(*b"DXIL", b"TAA_Utilities_CS_Disocclusion")), None);
        assert_eq!(
            classify(&container(*b"DXIL", b"TAA2U_CS_TAA2_Resolve_Wrapped")),
            Some("TAA2U_CS_TAA2_Resolve")
        );
    }
}
