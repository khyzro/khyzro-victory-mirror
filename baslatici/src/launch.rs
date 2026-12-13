use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::env_keys::{self, canonical, legacy};
use crate::launch_defaults::{DEFAULTS, FORWARDED, PLAIN_PROFILE_SETTINGS};
use crate::profiles::{PROFILE_KEYS, Profile, Runner};
use crate::setup;
use crate::supersample;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const PATH_SETTINGS: &[&str] = &[
    "VICTORY_CONFIG",
    "VICTORY_GAME_DIR",
    "VICTORY_CACHE_DIR",
    "VICTORY_DATA_DIR",
    "VICTORY_D3D12_ADAPTER",
    "VICTORY_FIDELITYFX_DIR",
    "VICTORY_STREAMLINE_DIR",
];

const LOW_SHADOWS: &str = "directionalShadowQuality=1,localShadowQuality=0,terrainShadowQuality=0,ambientLightingQuality=0";
const NATIVE_LIGHTING: &str = "globalIlluminationQuality=1,reflectionQuality=0,volumetricsQuality=0,volumetricsLightingQuality=0,volumetricsRaymarchQuality=0";
const LOW_LIGHTING: &str = "lightingQuality=0,particleLightingQuality=0,scatteringVolumeQuality=0";
const PLAYER_LOG: &str = "warn,victory::run=info,victory_loader=info,victory_gpu::host=info,victory_gpu::native60_memory=info,victory_gpu::pool=info,victory::send_snapshot=info,victory::passes=info";

pub(crate) struct Runtime {
    pub(crate) defaults: BTreeMap<String, String>,
    pub(crate) passed: BTreeSet<String>,
    pub(crate) base: BTreeMap<String, String>,
}

impl Runtime {
    pub(crate) fn load(root: &Path) -> Self {
        let defaults = DEFAULTS
            .iter()
            .map(|&(key, value)| (canonical(key).into(), value.into()))
            .collect();
        let passed = FORWARDED
            .iter()
            .chain(PATH_SETTINGS)
            .map(|key| canonical(key).into())
            .collect();
        let mut base = if setup::is_local_installation(root) {
            desktop_overrides(root)
        } else {
            BTreeMap::new()
        };
        base.entry(canonical("VICTORY_BORDERLESS").into())
            .or_insert_with(|| "1".into());
        Self {
            defaults,
            passed,
            base,
        }
    }
}

// Migrate the existing local shortcut's user preferences. The portable path
// never reads it, and neither path executes it or needs it to start.
fn desktop_overrides(root: &Path) -> BTreeMap<String, String> {
    let text = env::var_os("USERPROFILE")
        .and_then(|home| {
            fs::read_to_string(Path::new(&home).join("Desktop/GTA6 Kenarsiz.bat")).ok()
        })
        .unwrap_or_default();
    let belongs_to_root = text.lines().any(|line| {
        let line = line.trim();
        line.get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cd /d "))
            && fs::canonicalize(line[6..].trim_matches('"'))
                .ok()
                .zip(fs::canonicalize(root).ok())
                .is_some_and(|(target, root)| target == root)
    });
    if !belongs_to_root {
        return BTreeMap::new();
    }
    env_keys::canonicalize(text.lines().filter_map(|line| {
        let (key, value) = line
            .trim()
            .strip_prefix("set \"")?
            .strip_suffix('"')?
            .split_once('=')?;
        env_keys::is_setting(key).then(|| (key.to_owned(), value.to_owned()))
    }))
}

fn env_value(key: &str) -> Option<OsString> {
    env::var_os(canonical(key))
        .or_else(|| env::var_os(key))
        .filter(|value| !value.is_empty())
}

pub(crate) struct Session {
    pub(crate) work_dir: PathBuf,
    pub(crate) runner: PathBuf,
    pub(crate) game_dir: PathBuf,
    pub(crate) cache_dir: PathBuf,
    pub(crate) environment: BTreeMap<String, OsString>,
    root: PathBuf,
    plain: bool,
    profile: Profile,
}

impl Session {
    pub(crate) fn new(
        root: &Path,
        runner: Runner,
        profile: Profile,
        game_dir: PathBuf,
        runtime: &Runtime,
        selected: &BTreeMap<String, String>,
    ) -> io::Result<Self> {
        let executable = runner.path(root);
        if !executable.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                executable.display().to_string(),
            ));
        }
        let plain = runner == Runner::Player && profile == Profile::Native1440p60;
        let work_dir = setup::runtime_workspace(root);
        let mut environment: BTreeMap<String, OsString> = runtime
            .defaults
            .iter()
            .map(|(key, value)| (key.clone(), value.into()))
            .collect();
        for &key in PROFILE_KEYS {
            if let Some(value) = profile.default_value(key, runner) {
                environment.insert(canonical(key).into(), value.into());
            }
        }
        if let Some(path) = setup::default_shader_directory(root) {
            environment.insert(
                canonical("VICTORY_SHADER_REPLACE").into(),
                path.into_os_string(),
            );
        }
        for &key in FORWARDED.iter().chain(PATH_SETTINGS) {
            let name = canonical(key);
            let value = selected
                .get(name)
                .map(OsString::from)
                .or_else(|| env_value(key));
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                environment.insert(name.into(), value);
            }
        }
        if plain {
            for &key in PLAIN_PROFILE_SETTINGS {
                environment.remove(canonical(key));
            }
            environment.insert(canonical("VICTORY_SEND_STAGE").into(), "1".into());
            environment.insert(canonical("VICTORY_LOG").into(), PLAYER_LOG.into());
        } else if let Some(value) = env_value("AMERICAS_BENCH_KEYS") {
            environment.insert(canonical("VICTORY_KEYS").into(), value);
        }
        for key in environment
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .chain(PROFILE_KEYS.iter().map(|key| canonical(key).to_owned()))
        {
            if let Some(value) = profile.fixed(&key, runner) {
                environment.insert(key, value.into());
            } else if let Some(value) = profile.default_value(&key, runner) {
                environment.entry(key).or_insert_with(|| value.into());
            }
        }
        if environment
            .get(canonical("VICTORY_NATIVE60_CASCADE_1024"))
            .is_some_and(|value| value != "1")
            || profile != Profile::Native1440p60
        {
            environment.remove(canonical("VICTORY_NATIVE60_CASCADE_1024"));
        }
        // FSR sets its own scene size from the output: left alone with it.
        let setting = |key| {
            environment
                .get(canonical(key))
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        if matches!(setting("VICTORY_FSR_4K").as_str(), "" | "0")
            && let Ok(scale) = setting("VICTORY_RENDER_SCALE").trim().parse::<f64>()
            && scale > 1.0
        {
            if let Some(size) = supersample::larger_output(&setting("VICTORY_OUTPUT"), &scale.to_string()) {
                environment.insert(canonical("VICTORY_OUTPUT").into(), size.into());
            }
            environment.insert(canonical("VICTORY_RENDER_SCALE").into(), "1.0".into());
        }
        let quality = match profile {
            Profile::Default => &[][..],
            Profile::PerformanceTest => &["directionalShadowQuality=1"][..],
            Profile::Performance67Test => &[LOW_SHADOWS][..],
            Profile::Performance62Test => &[
                LOW_SHADOWS,
                "reflectionQuality=0,volumetricsQuality=0,volumetricsLightingQuality=0,volumetricsRaymarchQuality=0",
                LOW_LIGHTING,
            ][..],
            Profile::Native1440pPerf => &[LOW_SHADOWS, NATIVE_LIGHTING][..],
            Profile::Native1440p60 => &[LOW_SHADOWS, NATIVE_LIGHTING, LOW_LIGHTING][..],
        };
        if !quality.is_empty() {
            let value = environment
                .entry(canonical("VICTORY_TITLE_QUALITY").into())
                .or_default();
            value.push(",");
            value.push(quality.join(","));
        }
        let cache_key = canonical("VICTORY_CACHE_DIR");
        let cache_dir = environment.get(cache_key).map_or_else(
            || setup::default_cache_directory(root),
            |path| work_dir.join(path),
        );
        environment.insert(cache_key.into(), cache_dir.as_os_str().into());
        environment.insert(
            canonical("VICTORY_GAME_DIR").into(),
            game_dir.as_os_str().into(),
        );
        environment
            .entry(canonical("VICTORY_DATA_DIR").into())
            .or_insert_with(|| setup::default_runtime_data_directory(root).into_os_string());
        environment
            .entry(canonical("VICTORY_KEYMAP").into())
            .or_insert_with(|| setup::default_keymap_path(root).into_os_string());
        let ffx = setup::fidelityfx_directory(root);
        if ffx.join("amd_fidelityfx_upscaler_dx12.dll").is_file() {
            environment
                .entry(canonical("VICTORY_FIDELITYFX_DIR").into())
                .or_insert_with(|| ffx.into_os_string());
        }
        Ok(Self {
            work_dir,
            runner: executable,
            game_dir,
            cache_dir,
            environment,
            root: root.into(),
            plain,
            profile,
        })
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(&self.runner);
        // Isolate the child's settings without modifying the launcher's environment.
        for (key, _) in env::vars_os() {
            let name = key.to_string_lossy().to_ascii_uppercase();
            if env_keys::is_setting(&name) || name.starts_with("AMERICAS_") {
                command.env_remove(key);
            }
        }
        for (key, value) in &self.environment {
            command.env(key, value);
            if !self.plain && legacy(key) != key {
                command.env(legacy(key), value);
            }
        }
        command
            .current_dir(&self.work_dir)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null());
        command
    }

    pub(crate) fn play(&self) -> io::Result<(Child, PathBuf)> {
        let base = if setup::is_local_installation(&self.root) {
            self.root
                .join("preparation/benchmarks/player-live/sessions")
        } else {
            setup::launcher_data_dir(&self.root).join("logs")
        };
        let path = log_directory(&base, "play")?;
        let log_path = path.join("player.log");
        let mut log = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&log_path)?;
        let mut command = self.command();
        command
            .arg("run")
            .arg(setup::game_executable(&self.game_dir))
            .args(["--execute", "--console", "series-x"]);
        let present_key = canonical("VICTORY_PRESENT_TIMES");
        let present_path = self
            .environment
            .get(present_key)
            .map(|value| self.root.join(value))
            .or_else(|| {
                (!self.plain
                    && env_value("AMERICAS_LIVE_MEASUREMENT").as_deref() != Some("0".as_ref()))
                .then(|| path.join("presents.csv"))
            });
        if let Some(present_path) = &present_path {
            command
                .env(present_key, present_path)
                .env(legacy(present_key), present_path);
        }
        writeln!(
            log,
            "Player launch build=release profile={} runner={} capture={}",
            self.profile.id(),
            self.runner.display(),
            if present_path.is_some() { "on" } else { "off" }
        )?;
        let get = |key| {
            self.environment
                .get(canonical(key))
                .map(|value| value.to_string_lossy())
                .unwrap_or_default()
        };
        writeln!(
            log,
            "Graphics output={} render_scale={} rt_preset={} bvh={} fsr={} fsr_fg={} dlss={} dlss_fg={}",
            get("VICTORY_OUTPUT"),
            get("VICTORY_RENDER_SCALE"),
            get("VICTORY_RT_PRESET"),
            get("VICTORY_BVH_BUILDER"),
            get("VICTORY_FSR_4K"),
            get("VICTORY_FSR_FRAMEGEN"),
            get("VICTORY_DLSS"),
            get("VICTORY_DLSS_FRAMEGEN")
        )?;
        let stderr = log.try_clone()?;
        let child = command
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr))
            .spawn()?;
        Ok((child, log_path))
    }
}

pub(crate) fn log_directory(base: &Path, prefix: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(base)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = base.join(format!("{prefix}-{stamp}-{}", std::process::id()));
    fs::create_dir(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_player_profile_forwards_selected_sky_fill() -> io::Result<()> {
        let root = log_directory(&env::temp_dir(), "khyzro-custom-sky-test")?;
        let runner = root.join("victory.exe");
        fs::write(&runner, [])?;
        let key = "KHYZRO_NATIVE60_EXTERIOR_SKY_FILL";
        let selected = BTreeMap::from([(key.to_owned(), "0.065".to_owned())]);
        let session = Session::new(
            &root,
            Runner::Player,
            Profile::Default,
            root.clone(),
            &Runtime::load(&root),
            &selected,
        );
        fs::remove_file(runner)?;
        fs::remove_dir(&root)?;
        assert_eq!(
            session?.environment.get(key).map(OsString::as_os_str),
            Some("0.065".as_ref())
        );
        Ok(())
    }

    #[test]
    fn balanced_default_profile_applies_visual_and_safe_o49_defaults() -> io::Result<()> {
        let root = log_directory(&env::temp_dir(), "khyzro-balanced-default-test")?;
        let runner = root.join("victory.exe");
        fs::write(&runner, [])?;
        let session = Session::new(
            &root,
            Runner::Player,
            Profile::Default,
            root.clone(),
            &Runtime::load(&root),
            &BTreeMap::new(),
        )?;
        fs::remove_file(runner)?;
        fs::remove_dir(&root)?;
        let value = |key| {
            session
                .environment
                .get(canonical(key))
                .map(OsString::as_os_str)
        };
        for (key, expected) in [
            ("VICTORY_OUTPUT", "2560x1440"),
            ("VICTORY_RENDER_SCALE", "1.0"),
            ("VICTORY_FSR_4K", "0"),
            ("VICTORY_FSR_VERSION", "3.1"),
            ("VICTORY_FSR_FRAMEGEN", "0"),
            ("VICTORY_GLASS_SSR", "0"),
            ("VICTORY_AMBIENT_WINDOW_AIR", "1"),
            ("VICTORY_AMBIENT_AIR", "0"),
            ("VICTORY_SKIP_BINK", "0"),
            ("VICTORY_SMALL_CULL", "2.0"),
            ("VICTORY_PIPELINE_BOOK", "1"),
            ("VICTORY_WATCH_VIEW_PROTECTION", "1"),
            ("VICTORY_MIRROR_CACHE_SHARDS", "1"),
            ("VICTORY_NATIVE60_DEFER_CARD_TRIM", "1"),
            ("VICTORY_SEND_STAGE", "1"),
            ("VICTORY_NATIVE60_HELPER_UAV_TAIL", "2"),
            ("VICTORY_SEND_LARGE_RESERVE", "1"),
            ("VICTORY_SHARED_8M_RESERVE", "1"),
        ] {
            assert_eq!(value(key), Some(expected.as_ref()), "{key}");
        }
        assert!(value("VICTORY_LOD_SCALE").is_none(), "LOD stays at game default");
        Ok(())
    }

    #[test]
    fn the_buffers_video_memory_can_be_chosen() -> io::Result<()> {
        let root = log_directory(&env::temp_dir(), "khyzro-buffer-vram-test")?;
        let runner = root.join("victory.exe");
        fs::write(&runner, [])?;
        let runtime = Runtime::load(&root);
        let sent = |profile, chosen: Option<&str>| -> io::Result<[OsString; 2]> {
            let selected = chosen
                .map(|value| (canonical("VICTORY_WINDOWS_BAR_MB").to_owned(), value.to_owned()))
                .into_iter()
                .collect();
            let session = Session::new(&root, Runner::Player, profile, root.clone(), &runtime, &selected)?;
            Ok(["VICTORY_WINDOWS_BAR_MB", "VICTORY_WINDOWS_BAR_16GB_MB"]
                .map(|key| session.environment.get(canonical(key)).cloned().unwrap_or_default()))
        };
        let mut seen = Vec::new();
        for profile in [Profile::Default, Profile::Native1440p60] {
            seen.push((sent(profile, None)?, sent(profile, Some("1024"))?));
        }
        fs::remove_file(runner)?;
        fs::remove_dir(&root)?;
        for (default, chosen) in seen {
            assert_eq!(default, ["4096", "4096"]);
            assert_eq!(chosen, ["1024", "4096"]);
        }
        Ok(())
    }

    #[test]
    fn a_scale_above_one_is_sent_as_a_larger_output_without_fsr() -> io::Result<()> {
        let root = log_directory(&env::temp_dir(), "khyzro-supersample-test")?;
        let runner = root.join("victory.exe");
        fs::write(&runner, [])?;
        let runtime = Runtime::load(&root);
        let sent = |profile, settings: [(&str, &str); 3]| -> io::Result<(OsString, OsString)> {
            let selected = settings.map(|(key, value)| (canonical(key).into(), value.into())).into();
            let session = Session::new(&root, Runner::Player, profile, root.clone(), &runtime, &selected)?;
            let value = |key| session.environment.get(canonical(key)).cloned().unwrap_or_default();
            Ok((value("VICTORY_OUTPUT"), value("VICTORY_RENDER_SCALE")))
        };
        let settings = |scale, fsr| {
            [("VICTORY_OUTPUT", "2560x1440"), ("VICTORY_RENDER_SCALE", scale), ("VICTORY_FSR_4K", fsr)]
        };
        let larger = sent(Profile::Default, settings("1.5", "0"))?;
        let same = sent(Profile::Default, settings("0.75", "0"))?;
        let fsr = sent(Profile::Default, settings("1.5", "quality"))?;
        let fixed = sent(Profile::Native1440p60, settings("1.5", "0"))?;
        fs::remove_file(runner)?;
        fs::remove_dir(&root)?;
        assert_eq!(larger, ("3840x2160".into(), "1.0".into()));
        assert_eq!(same, ("2560x1440".into(), "0.75".into()));
        assert_eq!(fsr.0, OsString::from("2560x1440"));
        assert_eq!(fixed, ("2560x1440".into(), "1.0".into()));
        Ok(())
    }

    #[test]
    fn player_profile_keeps_o49_settings_and_filters_injected_capture() -> io::Result<()> {
        let root = log_directory(&env::temp_dir(), "khyzro-launch-test")?;
        let runner = root.join("victory.exe");
        fs::write(&runner, [])?;
        let runtime = Runtime::load(&root);
        let selected = BTreeMap::from_iter(
            [
                ("VICTORY_LOD_SCALE", "0.5"),
                ("VICTORY_SMALL_CULL", "2.0"),
                ("VICTORY_PRESENT_TIMES", "presents.csv"),
                ("VICTORY_SEND_STAGE", "0"),
                ("VICTORY_OUTPUT", "3840x2160"),
                ("VICTORY_FSR_4K", "quality"),
                ("VICTORY_NATIVE60_EXTERIOR_SKY_FILL", "0"),
            ]
            .map(|(key, value)| (canonical(key).into(), value.into())),
        );
        let session = Session::new(
            &root,
            Runner::Player,
            Profile::Native1440p60,
            root.clone(),
            &runtime,
            &selected,
        )?;
        fs::remove_file(runner)?;
        fs::remove_dir(&root)?;
        let value = |key| {
            session
                .environment
                .get(canonical(key))
                .map(OsString::as_os_str)
        };
        for (key, expected) in [
            ("VICTORY_RT_PRESET", "nort-native60"),
            ("VICTORY_BVH_BUILDER", "0"),
            ("VICTORY_OUTPUT", "2560x1440"),
            ("VICTORY_RENDER_SCALE", "1.0"),
            ("VICTORY_LOD_SCALE", "0.18"),
            ("VICTORY_SMALL_CULL", "10.0"),
            ("VICTORY_NATIVE60_AMBIENT_BYPASS", "interior"),
            ("VICTORY_NATIVE60_TERRAIN_GLINTS_LITE", "1"),
            ("VICTORY_NATIVE60_TAA_SINGLE_TAP", "1"),
            ("VICTORY_NATIVE60_EXTERIOR_SKY_FILL", "0"),
            ("VICTORY_SEND_STAGE", "1"),
            ("VICTORY_WATCH_VIEW_PROTECTION", "1"),
            ("VICTORY_MIRROR_CACHE_SHARDS", "1"),
            ("VICTORY_NATIVE60_DEFER_CARD_TRIM", "1"),
            ("VICTORY_NATIVE60_HELPER_UAV_TAIL", "2"),
            ("VICTORY_SEND_LARGE_RESERVE", "1"),
            ("VICTORY_SHARED_8M_RESERVE", "1"),
            ("VICTORY_FSR_4K", "0"),
            ("VICTORY_FSR_FRAMEGEN", "0"),
            ("VICTORY_DLSS", "0"),
            ("VICTORY_DLSS_FRAMEGEN", "0"),
        ] {
            assert_eq!(value(key), Some(expected.as_ref()), "{key}");
        }
        assert!(value("VICTORY_PRESENT_TIMES").is_none());
        assert_eq!(session.command().get_current_dir(), Some(root.as_path()));
        Ok(())
    }
}
