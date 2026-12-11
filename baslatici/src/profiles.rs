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
    PerformanceTest,
    Performance67Test,
    Performance62Test,
    Native1440pPerf,
    Native1440p60,
}

impl Profile {
    pub(crate) const ALL: [Self; 6] = [
        Self::Default,
        Self::PerformanceTest,
        Self::Performance67Test,
        Self::Performance62Test,
        Self::Native1440pPerf,
        Self::Native1440p60,
    ];

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::Default
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::PerformanceTest => "PerformanceTest",
            Self::Performance67Test => "Performance67Test",
            Self::Performance62Test => "Performance62Test",
            Self::Native1440pPerf => "Native1440pPerf",
            Self::Native1440p60 => "Native1440p60",
        }
    }

    pub(crate) fn label(self, language: Language) -> &'static str {
        match self {
            Self::Default => language.tr("Custom settings", "Kişisel ayarlar"),
            Self::PerformanceTest => language.tr("Performance · 75%", "Performans · %75"),
            Self::Performance67Test => language.tr("Performance · 67%", "Performans · %67"),
            Self::Performance62Test => language.tr("Performance · 62%", "Performans · %62"),
            Self::Native1440pPerf => {
                language.tr("Native 1440p · Performance", "Doğal 1440p · Performans")
            }
            Self::Native1440p60 => language.tr(
                "Native 1440p · 60 FPS target",
                "Doğal 1440p · 60 FPS hedefi",
            ),
        }
    }

    pub(crate) fn description(self, language: Language) -> &'static str {
        match self {
            Self::Default => language.tr("Uses your Display settings.", "Görüntü bölümündeki kişisel ayarlarınla açılır."),
            Self::PerformanceTest => language.tr("75% render scale with lower sun shadow quality.", "İç çözünürlük %75. Güneş gölgelerinin kalitesi düşer."),
            Self::Performance67Test => language.tr("67% render scale with lower-quality shadows and ambient lighting.", "İç çözünürlük %67. Gölgeler ve ortam ışığı daha düşük kalitede."),
            Self::Performance62Test => language.tr("62% render scale with fewer effects and lower detail. FSR and frame generation are off.", "İç çözünürlük %62. Daha az efekt ve detay. FSR ve kare üretimi kapalı."),
            Self::Native1440pPerf => language.tr("Native 2560×1440 with reduced effects. Ray tracing, FSR and frame generation are off.", "2560×1440 · %100 iç ölçek. RT, FSR ve kare üretimi kapalı. Efekt kalitesi düşürülür."),
            Self::Native1440p60 => language.tr("Native 2560×1440 with less distant detail and fewer lighting effects. Ray tracing, FSR and frame generation are off.", "2560×1440 · %100 iç ölçek. RT, FSR ve kare üretimi kapalı. Uzak detaylar ve ışık efektleri azaltılır."),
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
            (Self::Default, Runner::Player, "VICTORY_NATIVE60_EXTERIOR_SKY_FILL") => Some("0"),
            (Self::Native1440p60, Runner::Player, "VICTORY_NATIVE60_EXTERIOR_SKY_FILL") => {
                Some("0.055")
            }
            (Self::Native1440p60, Runner::Player, "VICTORY_LOD_SCALE") => Some("0.30"),
            (Self::Native1440p60, Runner::Player, "VICTORY_SMALL_CULL") => Some("3.5"),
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
    fn native60_uses_the_selected_runners_detail_defaults() {
        let profile = Profile::Native1440p60;
        assert!(profile.supported_by(Runner::Player));
        assert!(profile.supported_by(Runner::WaterCandidate));
        assert!(!Profile::Native1440pPerf.supported_by(Runner::Player));
        assert!(Profile::Native1440pPerf.supported_by(Runner::WaterCandidate));
        assert_eq!(
            profile.default_value("VICTORY_LOD_SCALE", Runner::Player),
            Some("0.30")
        );
        assert_eq!(
            profile.default_value("VICTORY_SMALL_CULL", Runner::Player),
            Some("3.5")
        );
        assert_eq!(
            profile.default_value("VICTORY_LOD_SCALE", Runner::WaterCandidate),
            Some("0.25")
        );
        assert_eq!(
            profile.default_value("VICTORY_SMALL_CULL", Runner::WaterCandidate),
            Some("6.0")
        );
    }
}
