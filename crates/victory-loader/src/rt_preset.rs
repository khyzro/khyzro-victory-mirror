//! PC ray-tracing GI preset tuning (`VICTORY_RT_PRESET`, off by default).
//!
//! In `game_scarlett_master.exe` (1.0.2.1), `globalIlluminationQuality`
//! (live value `1` on Series X) indexes a table of four 256-byte presets at
//! `+0x6b4d760` (getter `+0x5451e10`), so Series X runs **Preset 1** at
//! `+0x6b4d860`.
//!
//! Key fields verified via Ghidra (`FUN_141ee7bc0`, `FUN_141eea9e0`,
//! `FUN_140cd3b40`, `FUN_143566be0`, `FUN_14358df90`, `FUN_143594a70`,
//! `FUN_143598fe0`):
//! - `+0x04` (`u32`): max depth layers / probes per 32×32 tile (`4` in P1, `2` in P0)
//! - `+0x08` (`f32`): ScreenProbe ray-count multiplier (`1.0` in all stock presets;
//!   directly scales `tiles_x * tiles_y * 128` rays in `CS_ScreenProbes_TraceRays`)
//! - `+0x20/+0x24/+0x28` (`[u32; 3]`): RT VBuffer / Reflection / Alpha resolution
//!   divisor shifts (`1` → `1 << 1 = 2` half-res in stock, `2` → `1 << 2 = 4`
//!   quarter-res; all target dimensions & CB tile counts are computed dynamically)
//! - `+0x40` (`u32`): GI ray/probe budget (`24` in P1, `12` in P0)
//! - `+0x50..+0x5c` (`[f32; 4]`): glossy reflection roughness cutoff `[0.3, 0.4, 0.3, 0.3]`
//! - `+0x80..+0xac` (`[f32; 12]`): specular roughness ramps (`0.75..1.0` in P1, `0.5..1.0` in P0)
//! - `+0xbc..+0xc0` (`[u8; 5]`): GI pass/feature enable flags (`1` in P1, `0` in P0)
//! - `+0xdc..+0xe4` (`[f32; 3]`): far trace distances packed as fp16 (`50.0` in P1, `0.0` in P0)
//! - `+0xf8` (`u32`): GI cache buffer capacity tier (`5` → 4096/32768 in P1, `3` → 3072/24576 in P0)
//!
//! Opt-in via `VICTORY_RT_PRESET`:
//! - `balanced`: keeps half-res VBuffer (`+0x20/+0x24/+0x28 = 1`) and all P1
//!   GI features (`+0xbc..+0xc0 = 1`) while halving ScreenProbe rays
//!   (`+0x08: 1.0 → 0.5`), max tile layers (`+0x04: 4 → 2`), and GI budget
//!   (`+0x40: 24 → 12`), tightening glossy roughness cutoff (`0.3/0.4 → 0.2/0.3`),
//!   and trimming trace distance (`50 → 35`).
//! - `performance`: targets 30+ fps in dense urban areas by cutting ScreenProbe
//!   rays to `35%` (`+0x08: 1.0 → 0.35`), dropping RT VBuffer/Reflection/Alpha
//!   targets to quarter-res (`+0x20/+0x24/+0x28: 1 → 2`), and using Preset 0's
//!   smaller cache tier (`+0xf8: 5 → 3`), specular ramps, and disabled extra
//!   subpass (`+0xbc..+0xc0 → 0`).
//!
//! All 256 bytes of Preset 1 are verified before patching so another build is
//! left untouched.

/// Image RVA of GI Preset 1 (`globalIlluminationQuality = 1`, Series X live).
pub const PRESET1_AT: usize = 0x6b4d860;
/// Size of one GI preset entry in bytes.
pub const PRESET_LEN: usize = 256;

// The directional shadow size getter (RVA 0x1ce8bb0) uses one table value
// for the cascade height and four times that value for the atlas width.
// The getter falls back to 1024 when there is no matching quality index.
#[cfg(windows)]
const CASCADE_SIZES_AT: usize = 0x63deff8;
#[cfg(windows)]
const CASCADE_SIZES: [u8; 16] = [
    0x00, 0x06, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00,
    0x00, 0x08, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00,
];

/// Exact 256-byte stock Series X Preset 1 from `game_scarlett_master.exe` (1.0.2.1).
pub const EXPECTED_PRESET1: [u8; PRESET_LEN] = [
    0x20, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0x40,
    0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x9a, 0x99, 0x99, 0x3e, 0xcd, 0xcc, 0xcc, 0x3e, 0x9a, 0x99, 0x99, 0x3e, 0x9a, 0x99, 0x99, 0x3e,
    0x00, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0x3f, 0x00, 0x00, 0x00, 0x3f,
    0x00, 0x00, 0x80, 0x3e, 0x00, 0x00, 0x40, 0x3f, 0x00, 0x00, 0x80, 0x3e, 0x00, 0x00, 0x80, 0x3e,
    0x00, 0x00, 0x40, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x40, 0x3f, 0x00, 0x00, 0x40, 0x3f,
    0x00, 0x00, 0x40, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x40, 0x3f, 0x00, 0x00, 0x40, 0x3f,
    0x00, 0x00, 0x40, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x40, 0x3f, 0x00, 0x00, 0x40, 0x3f,
    0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
    0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x48, 0x42,
    0x00, 0x00, 0x48, 0x42, 0x00, 0x00, 0x48, 0x42, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Selected PC RT tuning profile (`VICTORY_RT_PRESET`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Balanced,
    Performance,
    /// Minimal ScreenProbe / RT overhead when `VICTORY_BVH_BUILDER=0` (ambient
    /// stand-in supplies lighting, so RT trace/binning/probe work is wasted).
    NoRt,
    /// Reduced screen-space GI ray budget for the native-resolution test.
    NoRtPerformance,
    /// Smaller screen-space GI budget at native scene resolution.
    NoRtNative60,
}

impl Preset {
    pub fn name(self) -> &'static str {
        match self {
            Preset::Balanced => "balanced",
            Preset::Performance => "performance",
            Preset::NoRt => "nort",
            Preset::NoRtPerformance => "nort-performance",
            Preset::NoRtNative60 => "nort-native60",
        }
    }

    /// Builds the 256-byte patched Preset 1 buffer for this profile.
    pub fn bytes(self) -> [u8; PRESET_LEN] {
        let mut out = EXPECTED_PRESET1;
        let put_u32 = |buf: &mut [u8; PRESET_LEN], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        let put_f32 = |buf: &mut [u8; PRESET_LEN], off: usize, v: f32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        // Both RT profiles halve screen probes per tile (+0x04: 4 -> 2) and GI budget (+0x40: 24 -> 12).
        put_u32(&mut out, 0x04, 2);
        put_u32(&mut out, 0x40, 12);
        match self {
            Preset::Balanced => {
                // Halve ScreenProbe rays (+0x08: 1.0 -> 0.5) while keeping half-res
                // VBuffer (+0x20/+0x24/+0x28 = 1) and all P1 feature flags (+0xbc..+0xc0).
                // Tighten glossy roughness cutoff to P0's [0.2, 0.3] and trim trace distance 50 -> 35.
                put_f32(&mut out, 0x08, 0.5);
                for (off, v) in [(0x50, 0.2f32), (0x54, 0.3), (0x58, 0.2), (0x5c, 0.2)] {
                    put_f32(&mut out, off, v);
                }
                for off in [0xdc, 0xe0, 0xe4] {
                    put_f32(&mut out, off, 35.0);
                }
            }
            Preset::Performance => {
                // Cut ScreenProbe rays (+0x08: 1.0 -> 0.35) and drop RT VBuffer /
                // Reflection / Alpha targets from half-res (1) to quarter-res (2).
                // Also apply tighter glossy cutoff [0.15, 0.25], P0 specular ramps,
                // P0 extra-subpass flags off, and P0's smaller GI cache tier (5 -> 3).
                put_f32(&mut out, 0x08, 0.35);
                for off in [0x20, 0x24, 0x28] {
                    put_u32(&mut out, off, 2);
                }
                for (off, v) in [(0x50, 0.15f32), (0x54, 0.25), (0x58, 0.15), (0x5c, 0.15)] {
                    put_f32(&mut out, off, v);
                }
                for base in [0x80, 0x90, 0xa0] {
                    put_f32(&mut out, base, 0.5);
                    put_f32(&mut out, base + 4, 1.0);
                    put_f32(&mut out, base + 8, 0.5);
                    put_f32(&mut out, base + 12, 0.5);
                }
                for off in 0xbc..=0xc0 {
                    out[off] = 0;
                }
                for off in [0xdc, 0xe0, 0xe4] {
                    put_f32(&mut out, off, 0.0);
                }
                put_u32(&mut out, 0xf8, 3);
            }
            Preset::NoRt | Preset::NoRtPerformance | Preset::NoRtNative60 => {
                // When VICTORY_BVH_BUILDER=0, keep stock half-res reflection targets
                // (+0x20/+0x24/+0x28 = 1) and Opaque/Water/Alpha reflection flags
                // (+0xbc/+0xbd/+0xbe = 1) so SSR and water temporal resolve stay
                // aligned. Keep enough ScreenProbe screen-space traces (+0x04=2
                // layers/tile, +0x08=0.25 rays, +0x40=8 budget) so screen-space
                // GI bounce and denoising stay clean without fireflies, while
                // disabling RT shadow subpasses (+0xbf/+0xc0 = 0), zeroing far
                // BVH trace distances, and shrinking the GI cache tier (5 -> 3).
                put_u32(&mut out, 0x04, 2);
                let (ray_scale, budget) = match self {
                    Preset::NoRtPerformance => (0.125, 4),
                    Preset::NoRtNative60 => (0.0625, 2),
                    _ => (0.25, 8),
                };
                put_f32(&mut out, 0x08, ray_scale);
                put_u32(&mut out, 0x40, budget);
                out[0xbf] = 0;
                out[0xc0] = 0;
                for off in [0xdc, 0xe0, 0xe4] {
                    put_f32(&mut out, off, 0.0);
                }
                put_u32(&mut out, 0xf8, 3);
            }
        }
        out
    }
}

/// Parses a `VICTORY_RT_PRESET` name. Unset, `0`, `off` and `stock` leave the title preset alone.
pub fn parse(set: Option<&str>) -> Option<Preset> {
    match set.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("balanced" | "1") => Some(Preset::Balanced),
        Some("performance" | "perf" | "2") => Some(Preset::Performance),
        Some("nort" | "no_rt" | "minimal" | "3") => Some(Preset::NoRt),
        Some("nort-performance") => Some(Preset::NoRtPerformance),
        Some("nort-native60") => Some(Preset::NoRtNative60),
        _ => None,
    }
}

/// Returns the requested preset from `VICTORY_RT_PRESET`, if any.
pub fn asked() -> Option<Preset> {
    parse(victory_core::env::var("VICTORY_RT_PRESET").ok().as_deref())
}

/// `VICTORY_NATIVE60_DECALS_SHORT=1` keeps distant decals at the stock short draw distance.
pub(crate) fn short_decals_asked() -> bool {
    victory_core::env::var_os("VICTORY_NATIVE60_DECALS_SHORT").is_some_and(|value| value == "1")
        && asked() == Some(Preset::NoRtNative60)
        && !victory_core::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|value| value == "1")
}

/// What became of the patch site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// The stock table differs from the expected bytes.
    Differs,
    Failed(&'static str),
}

/// Checks `image` (`size` bytes at `base`) and patches Preset 1 at
/// `base + PRESET1_AT` when all 256 stock bytes match [`EXPECTED_PRESET1`].
/// Native60 can also opt into smaller reflection and directional shadow targets
/// or, with the BVH builder off, four ScreenProbe rays per tile.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, preset: Preset) -> Patched {
    // SAFETY: caller's contract.
    let done = unsafe { apply_at(base, size, PRESET1_AT, preset) };
    if done == Patched::Done
        && matches!(
            preset,
            Preset::NoRt | Preset::NoRtPerformance | Preset::NoRtNative60
        )
        && matches!(victory_core::env::var("VICTORY_NATIVE60_CASCADE_1024").as_deref(), Ok("1"))
    {
        // SAFETY: the same image and lifetime as the GI table above.
        let result = unsafe { apply_cascades_at(base, size, CASCADE_SIZES_AT) };
        match result {
            Patched::Done => tracing::info!(size = 1024, "native 1440p: directional shadow cascade size applied"),
            other => tracing::warn!(?other, "native 1440p: directional shadow cascade size unchanged"),
        }
    }
    done
}

#[cfg(windows)]
unsafe fn apply_at(base: usize, size: usize, site_at: usize, preset: Preset) -> Patched {
    let mut replacement = preset.bytes();
    let no_rt_preset = matches!(
        preset,
        Preset::NoRt | Preset::NoRtPerformance | Preset::NoRtNative60
    );
    let quarter_reflection = no_rt_preset
        && victory_core::env::var_os("VICTORY_NATIVE60_REFLECTION_QUARTER").is_some_and(|value| value == "1");
    if quarter_reflection {
        // Change the reflection divisor only. The game computes target extents
        // and tile counts from this preset field.
        replacement[0x24..0x28].copy_from_slice(&2u32.to_le_bytes());
    }
    let no_rt_without_bvh =
        no_rt_preset && !victory_core::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|value| value == "1");
    let screenprobe_four_rays = no_rt_without_bvh
        && victory_core::env::var_os("VICTORY_NATIVE60_SCREENPROBES_4RAYS").is_some_and(|value| value == "1");
    if screenprobe_four_rays {
        // 128 stock rays per tile scaled by 1/32 instead of 1/16.
        // Leave the title's layouts, pass enables, and history updates intact.
        replacement[0x08..0x0c].copy_from_slice(&0.03125f32.to_le_bytes());
    }
    let screenprobe_single_layer = no_rt_without_bvh
        && victory_core::env::var_os("VICTORY_NATIVE60_GI_SINGLE_LAYER").is_some_and(|value| value == "1");
    if screenprobe_single_layer {
        // Both history buffers are sized by the title from this field.
        // Tile dimensions, full-resolution output and all writes stay enabled.
        replacement[0x04..0x08].copy_from_slice(&1u32.to_le_bytes());
    }
    // SAFETY: caller's contract.
    let done = unsafe { patch_table(base, size, site_at, &EXPECTED_PRESET1, &replacement) };
    let offset = format_args!("{:#x}", site_at);
    match done {
        Patched::Done => tracing::info!(
            site = %offset,
            preset = preset.name(),
            quarter_reflection,
            screenprobe_four_rays,
            screenprobe_single_layer,
            "rt preset: patched GI preset 1 table (VICTORY_RT_PRESET)"
        ),
        Patched::Differs => tracing::warn!(
            site = %offset,
            "rt preset: not patched, GI preset 1 bytes differ from expected (another build?)"
        ),
        Patched::Failed(why) => tracing::warn!(site = %offset, why, "rt preset: not patched"),
    }
    done
}

#[cfg(windows)]
unsafe fn apply_cascades_at(base: usize, size: usize, site_at: usize) -> Patched {
    let mut table = CASCADE_SIZES;
    table[4..8].copy_from_slice(&1024u32.to_le_bytes());
    // SAFETY: caller's contract. The other quality levels keep their original sizes.
    unsafe { patch_table(base, size, site_at, &CASCADE_SIZES, &table) }
}

#[cfg(windows)]
unsafe fn patch_table<const N: usize>(
    base: usize,
    size: usize,
    site_at: usize,
    stock: &[u8; N],
    replacement: &[u8; N],
) -> Patched {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

    if site_at.checked_add(N).is_none_or(|end| end > size) {
        return Patched::Failed("outside the image");
    }
    let at = base + site_at;
    // SAFETY: inside the mapped image by the caller's contract and bounds above.
    if unsafe { std::slice::from_raw_parts(at as *const u8, N) } != stock {
        return Patched::Differs;
    }
    let mut old = 0;
    // SAFETY: the image is quiescent. The table is writable only for this copy.
    unsafe {
        if VirtualProtect(at as *const _, N, PAGE_READWRITE, &mut old) == 0 {
            return Patched::Failed("Windows would not make it writable");
        }
        std::ptr::copy_nonoverlapping(replacement.as_ptr(), at as *mut u8, N);
        VirtualProtect(at as *const _, N, old, &mut old);
    }
    Patched::Done
}

/// Applies `VICTORY_RT_PRESET` if set and returns the selected preset and result.
///
/// # Safety
/// Same as [`apply`].
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) -> Option<(Preset, Patched)> {
    let preset = asked()?;
    // SAFETY: caller's contract.
    Some((preset, unsafe { apply(base, size, preset) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_presets() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("")), None);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("stock")), None);
        assert_eq!(parse(Some("balanced")), Some(Preset::Balanced));
        assert_eq!(parse(Some("1")), Some(Preset::Balanced));
        assert_eq!(parse(Some("performance")), Some(Preset::Performance));
        assert_eq!(parse(Some("perf")), Some(Preset::Performance));
        assert_eq!(parse(Some("2")), Some(Preset::Performance));
    }

    #[cfg(windows)]
    #[test]
    fn cascade_override_only_changes_the_low_quality_entry() {
        let mut image = [0xa5; 48];
        image[16..32].copy_from_slice(&CASCADE_SIZES);
        // SAFETY: this test owns the table and has no concurrent users.
        let result = unsafe { apply_cascades_at(image.as_mut_ptr() as usize, image.len(), 16) };
        assert_eq!(result, Patched::Done);
        assert_eq!(&image[16..20], &CASCADE_SIZES[..4]);
        assert_eq!(&image[20..24], &1024u32.to_le_bytes());
        assert_eq!(&image[24..32], &CASCADE_SIZES[8..]);
        assert_eq!(&image[..16], &[0xa5; 16]);
        assert_eq!(&image[32..], &[0xa5; 16]);
        // SAFETY: the same table is still exclusive; the bytes are now different.
        let retry = unsafe { apply_cascades_at(image.as_mut_ptr() as usize, image.len(), 16) };
        assert_eq!(retry, Patched::Differs);
    }

    #[test]
    fn preset_fields_match_expected_layout() {
        let u32_at = |b: &[u8; PRESET_LEN], off: usize| {
            u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
        };
        let f32_at = |b: &[u8; PRESET_LEN], off: usize| {
            f32::from_le_bytes(b[off..off + 4].try_into().unwrap())
        };

        assert_eq!(u32_at(&EXPECTED_PRESET1, 0x00), 32);
        assert_eq!(u32_at(&EXPECTED_PRESET1, 0x04), 4);
        assert_eq!(f32_at(&EXPECTED_PRESET1, 0x08), 1.0);
        assert_eq!(u32_at(&EXPECTED_PRESET1, 0x20), 1);
        assert_eq!(u32_at(&EXPECTED_PRESET1, 0x24), 1);
        assert_eq!(u32_at(&EXPECTED_PRESET1, 0x28), 1);
        assert_eq!(u32_at(&EXPECTED_PRESET1, 0x40), 24);
        assert_eq!(f32_at(&EXPECTED_PRESET1, 0x50), 0.3);
        assert_eq!(f32_at(&EXPECTED_PRESET1, 0x54), 0.4);
        assert_eq!(f32_at(&EXPECTED_PRESET1, 0xdc), 50.0);
        assert_eq!(u32_at(&EXPECTED_PRESET1, 0xf8), 5);

        let bal = Preset::Balanced.bytes();
        assert_eq!(u32_at(&bal, 0x04), 2);
        assert_eq!(f32_at(&bal, 0x08), 0.5);
        assert_eq!(u32_at(&bal, 0x20), 1);
        assert_eq!(u32_at(&bal, 0x24), 1);
        assert_eq!(u32_at(&bal, 0x28), 1);
        assert_eq!(u32_at(&bal, 0x40), 12);
        assert_eq!(f32_at(&bal, 0x50), 0.2);
        assert_eq!(f32_at(&bal, 0x54), 0.3);
        assert_eq!(bal[0xbc..=0xc0], [1, 1, 1, 1, 1]);
        assert_eq!(f32_at(&bal, 0xdc), 35.0);
        assert_eq!(u32_at(&bal, 0xf8), 5);

        let perf = Preset::Performance.bytes();
        assert_eq!(u32_at(&perf, 0x04), 2);
        assert_eq!(f32_at(&perf, 0x08), 0.35);
        assert_eq!(u32_at(&perf, 0x20), 2);
        assert_eq!(u32_at(&perf, 0x24), 2);
        assert_eq!(u32_at(&perf, 0x28), 2);
        assert_eq!(u32_at(&perf, 0x40), 12);
        assert_eq!(f32_at(&perf, 0x50), 0.15);
        assert_eq!(f32_at(&perf, 0x54), 0.25);
        assert_eq!(perf[0xbc..=0xc0], [0, 0, 0, 0, 0]);
        assert_eq!(f32_at(&perf, 0xdc), 0.0);
        assert_eq!(u32_at(&perf, 0xf8), 3);

        let nort = Preset::NoRt.bytes();
        assert_eq!(u32_at(&nort, 0x04), 2);
        assert_eq!(f32_at(&nort, 0x08), 0.25);
        assert_eq!(u32_at(&nort, 0x20), 1);
        assert_eq!(u32_at(&nort, 0x24), 1);
        assert_eq!(u32_at(&nort, 0x28), 1);
        assert_eq!(u32_at(&nort, 0x40), 8);
        assert_eq!(nort[0xbc..=0xc0], [1, 1, 1, 0, 0]);
        assert_eq!(f32_at(&nort, 0xdc), 0.0);
        assert_eq!(u32_at(&nort, 0xf8), 3);

        let perf = parse(Some("nort-performance")).unwrap().bytes();
        assert_eq!(f32_at(&perf, 0x08), 0.125);
        assert_eq!(u32_at(&perf, 0x40), 4);
        // Screen-space reflections keep their original layouts and toggles.
        assert_eq!(&perf[0x20..0x2c], &nort[0x20..0x2c]);
        assert_eq!(&perf[0xbc..=0xc0], &nort[0xbc..=0xc0]);

        let preset = parse(Some("nort-native60")).unwrap();
        assert_eq!(preset.name(), "nort-native60");
        let bytes = preset.bytes();
        assert_eq!(f32_at(&bytes, 0x08), 0.0625);
        assert_eq!(u32_at(&bytes, 0x40), 2);
        assert_eq!(&bytes[0x20..0x2c], &perf[0x20..0x2c]);
        assert_eq!(&bytes[0xbc..=0xc0], &perf[0xbc..=0xc0]);
    }

    #[cfg(windows)]
    #[test]
    fn patches_matching_image_and_rejects_mismatched() {
        let mut fake = vec![0u8; 512];
        fake[64..64 + PRESET_LEN].copy_from_slice(&EXPECTED_PRESET1);
        // SAFETY: `fake` is a live writable buffer of 512 bytes.
        let r1 = unsafe { apply_at(fake.as_mut_ptr() as usize, fake.len(), 64, Preset::Balanced) };
        assert_eq!(r1, Patched::Done);
        assert_eq!(&fake[64..64 + PRESET_LEN], &Preset::Balanced.bytes());
        // Applying a second time must refuse because bytes no longer match stock.
        let r2 = unsafe {
            apply_at(
                fake.as_mut_ptr() as usize,
                fake.len(),
                64,
                Preset::Performance,
            )
        };
        assert_eq!(r2, Patched::Differs);
    }
}
