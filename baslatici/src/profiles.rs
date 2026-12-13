use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::env_keys;
use crate::i18n::Language;
use crate::setup;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum Runner {
    #[default]
    Player,
    WaterCandidate,
}

impl Runner {
    pub(crate) const ALL: [Self; 2] = [Self::Player, Self::WaterCandidate];

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::Player
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Player => "player",
            Self::WaterCandidate => "water-candidate",
        }
    }

    pub(crate) fn label(self, language: Language) -> &'static str {
        match self {
            Self::Player => language.tr("Player build", "Oyuncu sürümü"),
            Self::WaterCandidate => language.tr("Water fix build", "Su düzeltmeli sürüm"),
        }
    }

    pub(crate) fn path(self, root: &Path) -> PathBuf {
        match self {
            Self::Player => setup::player_runtime(root),
            Self::WaterCandidate if setup::is_local_installation(root) => root.join(
                "preparation/backups/20261210-barrier-dependencies/o37-clamp-ambient-bvh/release-water-resolve/victory.exe",
            ),
            Self::WaterCandidate => root.join("victory-water-candidate.exe"),
        }
    }

    pub(crate) fn available(self, root: &Path) -> bool {
        self.path(root).is_file()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum Profile {
    #[default]
    Default,
    #[serde(alias = "PerformanceExperimental")]
    Native1440p60,
    // Legacy variants kept for backward-compatible deserialization of older ayarlar.json files.
    PerformanceTest,
    Performance67Test,
    Performance62Test,
    Native1440pPerf,
}

pub(crate) const PROFILE_KEYS: &[&str] = &[
    "VICTORY_OUTPUT",
    "VICTORY_RENDER_SCALE",
    "VICTORY_RT_PRESET",
    "VICTORY_BVH_BUILDER",
    "VICTORY_UPSCALER",
    "VICTORY_FSR_4K",
    "VICTORY_FSR_VERSION",
    "VICTORY_FSR_FRAMEGEN",
    "VICTORY_DLSS",
    "VICTORY_DLSS_FRAMEGEN",
    "VICTORY_LOD_SCALE",
    "VICTORY_SMALL_CULL",
    "VICTORY_VEHICLE_LOD_BIAS",
    "VICTORY_GLASS_SSR",
    "VICTORY_AMBIENT_WINDOW_AIR",
    "VICTORY_AMBIENT_AIR",
    "VICTORY_SKIP_BINK",
    "VICTORY_PIPELINE_BOOK",
    "VICTORY_WATCH_VIEW_PROTECTION",
    "VICTORY_MIRROR_CACHE_SHARDS",
    "VICTORY_NATIVE60_DEFER_CARD_TRIM",
    "VICTORY_SEND_STAGE",
    "VICTORY_NATIVE60_HELPER_UAV_TAIL",
    "VICTORY_SEND_LARGE_RESERVE",
    "VICTORY_SHARED_8M_RESERVE",
    "VICTORY_NATIVE60_AMBIENT_BYPASS",
    "VICTORY_NATIVE60_TERRAIN_GLINTS_LITE",
    "VICTORY_NATIVE60_TAA_SINGLE_TAP",
    "VICTORY_NATIVE60_EXTERIOR_SKY_FILL",
    "VICTORY_INDIRECT_CLAMP",
    "VICTORY_TERRAIN_INDIRECT_PRODUCER",
    "VICTORY_LIBRARY_MAP",
];

impl Profile {
    pub(crate) const ALL: [Self; 2] = [Self::Default, Self::Native1440p60];

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::Default
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Native1440p60 => "Native1440p60",
            Self::PerformanceTest => "PerformanceTest",
            Self::Performance67Test => "Performance67Test",
            Self::Performance62Test => "Performance62Test",
            Self::Native1440pPerf => "Native1440pPerf",
        }
    }

    pub(crate) fn label(self, language: Language) -> &'static str {
        match self {
            Self::Default => language.tr("Default / Balanced", "Varsayılan / Dengeli"),
            Self::Native1440p60 => language.tr(
                "Performance (Experimental)",
                "Performans (Experimental)",
            ),
            Self::PerformanceTest => language.tr("Performance · 75%", "Performans · %75"),
            Self::Performance67Test => language.tr("Performance · 67%", "Performans · %67"),
            Self::Performance62Test => language.tr("Performance · 62%", "Performans · %62"),
            Self::Native1440pPerf => {
                language.tr("Native 1440p · Performance", "Doğal 1440p · Performans")
            }
        }
    }

    pub(crate) fn description(self, language: Language) -> &'static str {
        match self {
            Self::Default => language.tr(
                "Balanced Native 2560×1440 (1.0 scale, FSR/FG off) with safe O49 memory and lock improvements. Uses game default LOD and 2.0 small-object culling.",
                "Güvenli O49 bellek ve kilit iyileştirmeleriyle dengeli Doğal 2560×1440 (1,0 ölçek, FSR/FG kapalı). Oyun varsayılan LOD ve 2,0 küçük nesne eleme kullanır.",
            ),
            Self::Native1440p60 => language.tr(
                "High-FPS experimental Native 1440p profile (LOD 0.18, small-object culling 10.0, interior ambient, terrain glints lite). Ray tracing, FSR and frame generation are off.",
                "Yüksek FPS odaklı deneysel Doğal 1440p profili (LOD 0,18, küçük nesne eleme 10,0, iç mekân ambient, hafif arazi parıltısı). RT, FSR ve kare üretimi kapalı.",
            ),
            Self::PerformanceTest => language.tr("75% render scale with lower sun shadow quality.", "İç çözünürlük %75. Güneş gölgelerinin kalitesi düşer."),
            Self::Performance67Test => language.tr("67% render scale with lower-quality shadows and ambient lighting.", "İç çözünürlük %67. Gölgeler ve ortam ışığı daha düşük kalitede."),
            Self::Performance62Test => language.tr("62% render scale with fewer effects and lower detail. FSR and frame generation are off.", "İç çözünürlük %62. Daha az efekt ve detay. FSR ve kare üretimi kapalı."),
            Self::Native1440pPerf => language.tr("Native 2560×1440 with reduced effects. Ray tracing, FSR and frame generation are off.", "2560×1440 · %100 iç ölçek. RT, FSR ve kare üretimi kapalı. Efekt kalitesi düşürülür."),
        }
    }

    pub(crate) fn warning(self, language: Language) -> Option<&'static str> {
        match self {
            Self::Native1440p60 => Some(language.tr(
                "Experimental high-FPS profile: May cause early LOD transitions on mid-range trees or lighting shifts in night scenes.",
                "Deneysel yüksek FPS profili: Gece sahnelerinde ve orta mesafe ağaçlarda erken LOD geçişi veya ışık sapması oluşturabilir.",
            )),
            _ => None,
        }
    }

    pub(crate) fn supported_by(self, runner: Runner) -> bool {
        self != Self::Native1440pPerf || runner == Runner::WaterCandidate
    }

    fn native(self) -> bool {
        matches!(self, Self::Native1440pPerf | Self::Native1440p60)
    }

    // Values enforced for the selected profile when the runtime starts.
    pub(crate) fn fixed(self, key: &str, runner: Runner) -> Option<&'static str> {
        match (self, env_keys::legacy(key)) {
            (Self::PerformanceTest, "VICTORY_RENDER_SCALE") => Some("0.75"),
            (Self::Performance67Test, "VICTORY_RENDER_SCALE") => Some("0.67"),
            (Self::Performance62Test, "VICTORY_RENDER_SCALE") => Some("0.62"),
            (Self::Performance62Test, "VICTORY_LOD_SCALE")
            | (Self::Native1440pPerf, "VICTORY_LOD_SCALE") => Some("0.67"),
            (Self::Performance62Test, "VICTORY_SMALL_CULL") => Some("2.0"),
            (Self::Native1440p60, "VICTORY_LOD_SCALE") if runner == Runner::Player => Some("0.18"),
            (Self::Native1440p60, "VICTORY_SMALL_CULL") if runner == Runner::Player => Some("10.0"),
            (Self::Native1440p60, "VICTORY_NATIVE60_AMBIENT_BYPASS") => Some("interior"),
            (Self::Native1440p60, "VICTORY_NATIVE60_TERRAIN_GLINTS_LITE") => Some("1"),
            (_, "VICTORY_OUTPUT") if self.native() => Some("2560x1440"),
            (_, "VICTORY_RENDER_SCALE") if self.native() => Some("1.0"),
            (_, "VICTORY_BVH_BUILDER") if self.native() => Some("0"),
            (Self::Native1440pPerf, "VICTORY_RT_PRESET") => Some("nort-performance"),
            (Self::Native1440p60, "VICTORY_RT_PRESET") => Some("nort-native60"),
            (_, "VICTORY_UPSCALER") if self.native() || self == Self::Performance62Test => {
                Some("6")
            }
            (
                _,
                "VICTORY_FSR_4K"
                | "VICTORY_FSR_FRAMEGEN"
                | "VICTORY_DLSS"
                | "VICTORY_DLSS_FRAMEGEN",
            ) if self.native() || self == Self::Performance62Test => Some("0"),
            (_, "VICTORY_INDIRECT_CLAMP") if runner == Runner::WaterCandidate => {
                Some("producer-water")
            }
            (_, "VICTORY_LIBRARY_MAP") if runner == Runner::WaterCandidate => Some("0"),
            (_, "VICTORY_TERRAIN_INDIRECT_PRODUCER") if runner == Runner::WaterCandidate => {
                Some("1")
            }
            _ => None,
        }
    }

    pub(crate) fn default_value(self, key: &str, runner: Runner) -> Option<&'static str> {
        match (self, runner, env_keys::legacy(key)) {
            // Safe O49 memory, lock and staging reserve improvements stay on in both primary profiles.
            (Self::Default | Self::Native1440p60, Runner::Player, "VICTORY_WATCH_VIEW_PROTECTION") => {
                Some("1")
            }
            (Self::Default | Self::Native1440p60, Runner::Player, "VICTORY_MIRROR_CACHE_SHARDS") => {
                Some("1")
            }
            (Self::Default | Self::Native1440p60, Runner::Player, "VICTORY_NATIVE60_DEFER_CARD_TRIM") => {
                Some("1")
            }
            (Self::Default | Self::Native1440p60, Runner::Player, "VICTORY_SEND_STAGE") => {
                Some("1")
            }
            (Self::Default | Self::Native1440p60, Runner::Player, "VICTORY_NATIVE60_HELPER_UAV_TAIL") => {
                Some("2")
            }
            (Self::Default | Self::Native1440p60, Runner::Player, "VICTORY_SEND_LARGE_RESERVE") => {
                Some("1")
            }
            (Self::Default | Self::Native1440p60, Runner::Player, "VICTORY_SHARED_8M_RESERVE") => {
                Some("1")
            }
            // Balanced default profile (matches the current desktop ayarlar.json selection).
            (Self::Default, Runner::Player, "VICTORY_OUTPUT") => Some("2560x1440"),
            (Self::Default, Runner::Player, "VICTORY_RENDER_SCALE") => Some("1.0"),
            (Self::Default, Runner::Player, "VICTORY_FSR_4K") => Some("0"),
            (Self::Default, Runner::Player, "VICTORY_FSR_VERSION") => Some("3.1"),
            (Self::Default, Runner::Player, "VICTORY_FSR_FRAMEGEN") => Some("0"),
            (Self::Default, Runner::Player, "VICTORY_GLASS_SSR") => Some("0"),
            (Self::Default, Runner::Player, "VICTORY_AMBIENT_WINDOW_AIR") => Some("1"),
            (Self::Default, Runner::Player, "VICTORY_AMBIENT_AIR") => Some("0"),
            (Self::Default, Runner::Player, "VICTORY_SKIP_BINK") => Some("0"),
            (Self::Default, Runner::Player, "VICTORY_SMALL_CULL") => Some("2.0"),
            (Self::Default, Runner::Player, "VICTORY_PIPELINE_BOOK") => Some("1"),
            (Self::Default, Runner::Player, "VICTORY_NATIVE60_EXTERIOR_SKY_FILL") => Some("0"),
            // Experimental Performance profile defaults.
            (Self::Native1440p60, Runner::Player, "VICTORY_NATIVE60_EXTERIOR_SKY_FILL") => {
                Some("0.055")
            }
            (Self::Native1440p60, Runner::WaterCandidate, "VICTORY_LOD_SCALE") => Some("0.25"),
            (Self::Native1440p60, Runner::WaterCandidate, "VICTORY_SMALL_CULL") => Some("6.0"),
            (Self::Native1440p60, _, "VICTORY_NATIVE60_TAA_SINGLE_TAP") => Some("1"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Profile, Runner};
    use crate::i18n::Language;

    #[test]
    fn sky_fill_defaults_match_each_player_profile() {
        let key = "KHYZRO_NATIVE60_EXTERIOR_SKY_FILL";
        assert_eq!(Profile::Default.default_value(key, Runner::Player), Some("0"));
        assert_eq!(
            Profile::Native1440p60.default_value(key, Runner::Player),
            Some("0.055")
        );
    }

    #[test]
    fn balanced_and_experimental_profiles_expose_expected_settings() {
        assert_eq!(Profile::ALL, [Profile::Default, Profile::Native1440p60]);
        assert!(Profile::Native1440p60.supported_by(Runner::Player));
        assert!(Profile::Native1440p60.supported_by(Runner::WaterCandidate));
        assert!(!Profile::Native1440pPerf.supported_by(Runner::Player));
        assert!(Profile::Native1440pPerf.supported_by(Runner::WaterCandidate));
        assert!(Profile::Default.warning(Language::English).is_none());
        assert!(Profile::Native1440p60.warning(Language::Turkish).is_some());

        // Balanced default preserves game LOD and enables safe O49 memory/lock defaults.
        assert_eq!(
            Profile::Default.default_value("KHYZRO_LOD_SCALE", Runner::Player),
            None
        );
        assert_eq!(
            Profile::Default.default_value("KHYZRO_SMALL_CULL", Runner::Player),
            Some("2.0")
        );
        assert_eq!(
            Profile::Default.default_value("KHYZRO_OUTPUT", Runner::Player),
            Some("2560x1440")
        );
        assert_eq!(
            Profile::Default.default_value("KHYZRO_FSR_4K", Runner::Player),
            Some("0")
        );
        assert_eq!(
            Profile::Default.default_value("KHYZRO_WATCH_VIEW_PROTECTION", Runner::Player),
            Some("1")
        );
        assert_eq!(
            Profile::Default.default_value("KHYZRO_MIRROR_CACHE_SHARDS", Runner::Player),
            Some("1")
        );
        assert_eq!(
            Profile::Default.default_value("KHYZRO_DEFER_CARD_TRIM", Runner::Player),
            Some("1")
        );
        assert_eq!(
            Profile::Default.default_value("KHYZRO_NATIVE60_HELPER_UAV_TAIL", Runner::Player),
            Some("2")
        );

        // Experimental Performance enforces aggressive p60 visual thresholds.
        assert_eq!(
            Profile::Native1440p60.fixed("KHYZRO_LOD_SCALE", Runner::Player),
            Some("0.18")
        );
        assert_eq!(
            Profile::Native1440p60.fixed("KHYZRO_SMALL_CULL", Runner::Player),
            Some("10.0")
        );
        assert_eq!(
            Profile::Native1440p60.fixed("KHYZRO_NATIVE60_AMBIENT_BYPASS", Runner::Player),
            Some("interior")
        );
        assert_eq!(
            Profile::Native1440p60.fixed("KHYZRO_NATIVE60_TERRAIN_GLINTS_LITE", Runner::Player),
            Some("1")
        );
        assert_eq!(
            Profile::Native1440p60.default_value("VICTORY_LOD_SCALE", Runner::WaterCandidate),
            Some("0.25")
        );
        assert_eq!(
            Profile::Native1440p60.default_value("VICTORY_SMALL_CULL", Runner::WaterCandidate),
            Some("6.0")
        );
    }
}
