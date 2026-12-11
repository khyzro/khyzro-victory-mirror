use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::env_keys::{canonical, legacy};
use crate::i18n::Language;
use crate::profiles::Runner;
use crate::setup::{GAME_EXECUTABLE, runtime_workspace, validate_game_directory};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// Shader defaults from scripts/play.ps1 that are not in Americas-Runtime.ps1.
const SHADER_DEFAULTS: &[(&str, &str)] = &[
    ("VICTORY_PORT_CBV", "1"),
    ("VICTORY_SHADER_OPT", "255"),
    ("VICTORY_FAST_MATH", "1"),
    ("VICTORY_NATIVE_FP16", "1"),
    ("VICTORY_LEGACY_MUL", "data"),
    ("VICTORY_MESH_SPLIT", "0"),
];

pub(crate) const PATH_SETTINGS: &[&str] = &[
    "VICTORY_CONFIG",
    "VICTORY_GAME_DIR",
    "VICTORY_CACHE_DIR",
    "VICTORY_DATA_DIR",
    "VICTORY_D3D12_ADAPTER",
    "VICTORY_FIDELITYFX_DIR",
    "VICTORY_STREAMLINE_DIR",
];

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Cache,
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    UsedPipelines,
    Shaders,
    AllPipelines,
}

impl Stage {
    fn label(self, language: Language) -> &'static str {
        match self {
            Self::UsedPipelines => language.tr(
                "Preparing previously used PSOs",
                "Kullanılmış PSO’lar hazırlanıyor",
            ),
            Self::Shaders => language.tr("Translating shaders", "Shader’lar çevriliyor"),
            Self::AllPipelines => language.tr(
                "Preparing cataloged PSOs",
                "Katalogdaki PSO’lar hazırlanıyor",
            ),
        }
    }
}

pub(crate) struct Completion {
    pub success: bool,
    pub cancelled: bool,
    pub detail: String,
}

pub(crate) struct Job {
    work_dir: PathBuf,
    runner: PathBuf,
    game_dir: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    revisit_pipelines: bool,
    log_path: PathBuf,
    language: Language,
    began: Instant,
    stage: Stage,
    child: Option<Child>,
    cancelled: bool,
}

impl Job {
    /// `settings` holds the effective player environment, including launcher defaults.
    pub(crate) fn start(
        root: &Path,
        selected: Runner,
        mode: Mode,
        settings: &BTreeMap<String, String>,
        language: Language,
    ) -> io::Result<Self> {
        let work_dir = runtime_workspace(root);
        let portable = work_dir == root;
        let runner = selected.path(root);
        if !runner.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{} ({})",
                    language.tr(
                        "The selected runtime was not found",
                        "Seçilen oyun sürümü bulunamadı"
                    ),
                    runner.display()
                ),
            ));
        }

        let mut environment: BTreeMap<OsString, OsString> = BTreeMap::from_iter(
            SHADER_DEFAULTS
                .iter()
                .map(|&(key, value)| (canonical(key).into(), value.into())),
        );
        for &key in PATH_SETTINGS {
            let preferred = canonical(key);
            if let Some(value) = std::env::var_os(preferred)
                .or_else(|| std::env::var_os(key))
                .filter(|value| !value.is_empty())
            {
                environment.insert(preferred.into(), value);
            }
        }
        for (key, value) in settings {
            if (key.starts_with("VICTORY_") || key.starts_with("KHYZRO_")) && !value.is_empty() {
                let preferred = canonical(key);
                if key == preferred || !settings.contains_key(preferred) {
                    environment.insert(preferred.into(), value.into());
                }
            }
        }
        let shader_replace = canonical("VICTORY_SHADER_REPLACE");
        if let Some(path) = environment.get(std::ffi::OsStr::new(shader_replace))
            && Path::new(path).is_relative()
            && path != "0"
        {
            let full_path = std::path::absolute(work_dir.join(path))?;
            environment.insert(shader_replace.into(), full_path.into_os_string());
        }
        if selected == Runner::WaterCandidate {
            // Match the candidate's enforced settings in Americas-Runtime.ps1.
            environment.insert(
                canonical("VICTORY_INDIRECT_CLAMP").into(),
                "producer-water".into(),
            );
            environment.insert(
                canonical("VICTORY_TERRAIN_INDIRECT_PRODUCER").into(),
                "1".into(),
            );
            environment.insert(canonical("VICTORY_LIBRARY_MAP").into(), "0".into());
        }
        let game_key = canonical("VICTORY_GAME_DIR");
        let cache_key = canonical("VICTORY_CACHE_DIR");
        let game_dir = environment
            .get(std::ffi::OsStr::new(game_key))
            .map(|path| root.join(path))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    language.tr("Select the game folder first.", "Önce oyun klasörünü seç."),
                )
            })?;
        let game_dir = validate_game_directory(&game_dir).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "{} {GAME_EXECUTABLE} ({})",
                    language.tr(
                        "The game folder must contain",
                        "Oyun klasörü şu dosyayı içermeli"
                    ),
                    game_dir.display()
                ),
            )
        })?;
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let cache_dir = if let Some(path) = environment.get(std::ffi::OsStr::new(cache_key)) {
            work_dir.join(path)
        } else if portable {
            local.join("Khyzro/Victory/cache")
        } else {
            root.join("preparation/revictory-bedroom/cache")
        };
        let data_dir = if portable {
            "Khyzro/Victory/data"
        } else {
            "victory/comparison-cool-fox/data"
        };
        environment.insert(game_key.into(), game_dir.as_os_str().into());
        environment.insert(cache_key.into(), cache_dir.as_os_str().into());
        environment
            .entry(canonical("VICTORY_DATA_DIR").into())
            .or_insert_with(|| local.join(data_dir).into_os_string());
        // The CLI's completed-key list doesn't distinguish this PSO variant.
        let revisit_pipelines = [
            ("VICTORY_RT_PRESET", "nort-native60"),
            ("VICTORY_NATIVE60_TAA_SINGLE_TAP", "1"),
        ]
        .into_iter()
        .all(|(key, value)| {
            environment
                .get(std::ffi::OsStr::new(canonical(key)))
                .is_some_and(|v| v == value)
        });
        if selected == Runner::WaterCandidate {
            // The archived executable predates the new variable names.
            environment = environment
                .into_iter()
                .map(|(key, value)| (legacy(key.to_string_lossy().as_ref()).into(), value))
                .collect();
        }
        let stage = match mode {
            Mode::Cache => Stage::UsedPipelines,
            Mode::Full => Stage::Shaders,
        };
        let log_dir = root.join(r"baslatici\logs\warm");
        fs::create_dir_all(&log_dir)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let log_path = log_dir.join(format!("warm-{stamp}-{}.log", std::process::id()));
        let mut log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&log_path)?;
        writeln!(
            log,
            "{} {}",
            language.tr("Cache", "Önbellek"),
            cache_dir.display()
        )?;
        writeln!(
            log,
            "{} {}",
            language.tr("Runtime", "Oyun sürümü"),
            runner.display()
        )?;
        drop(log);

        let mut job = Self {
            work_dir,
            runner,
            game_dir,
            environment,
            revisit_pipelines,
            log_path,
            language,
            began: Instant::now(),
            stage,
            child: None,
            cancelled: false,
        };
        job.child = Some(job.spawn(stage)?);
        Ok(job)
    }

    fn spawn(&self, stage: Stage) -> io::Result<Child> {
        let mut log = OpenOptions::new().append(true).open(&self.log_path)?;
        writeln!(log, "\n{}", stage.label(self.language))?;
        let stderr = log.try_clone()?;
        let mut command = Command::new(&self.runner);
        match stage {
            Stage::UsedPipelines => {
                command.args(["warm", "--used"]);
            }
            Stage::Shaders => {
                command.arg("shaders").arg(&self.game_dir);
            }
            Stage::AllPipelines => {
                command.arg("warm");
            }
        }
        if stage != Stage::Shaders && self.revisit_pipelines {
            command.arg("--again");
        }
        // play.ps1 clears stale process-local overrides before applying settings.
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy().to_ascii_uppercase();
            if name.starts_with("VICTORY_") || name.starts_with("KHYZRO_") {
                command.env_remove(key);
            }
        }
        command
            .current_dir(&self.work_dir)
            .envs(&self.environment)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr))
            .spawn()
    }

    pub(crate) fn stage(&self, language: Language) -> &'static str {
        self.stage.label(language)
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.began.elapsed()
    }

    pub(crate) fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub(crate) fn can_cancel(&self) -> bool {
        // `warm` starts its own GPU worker processes. Killing only its parent
        // can interrupt pipeline-cache writes while those workers are active.
        self.stage == Stage::Shaders && !self.cancelled && self.child.is_some()
    }

    pub(crate) fn cancel(&mut self) -> io::Result<()> {
        if !self.can_cancel() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                self.language.tr(
                    "This phase cannot be cancelled.",
                    "Bu aşama iptal edilemiyor.",
                ),
            ));
        }
        if let Some(child) = self.child.as_mut()
            && child.try_wait()?.is_none()
        {
            child.kill()?;
            self.cancelled = true;
        }
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> io::Result<Option<Completion>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        let Some(status) = child.try_wait()? else {
            return Ok(None);
        };
        self.child = None;
        if self.cancelled {
            return Ok(Some(Completion {
                success: false,
                cancelled: true,
                detail: self
                    .language
                    .tr(
                        "Shader preparation was cancelled.",
                        "Shader hazırlığı iptal edildi.",
                    )
                    .into(),
            }));
        }
        if !status.success() {
            return Ok(Some(Completion {
                success: false,
                cancelled: false,
                detail: format!(
                    "{} ({status}).",
                    self.language
                        .tr("The warmup phase failed", "Önbellek hazırlığı hata verdi")
                ),
            }));
        }
        if self.stage == Stage::Shaders {
            self.child = Some(self.spawn(Stage::AllPipelines)?);
            self.stage = Stage::AllPipelines;
            return Ok(None);
        }
        Ok(Some(Completion {
            success: true,
            cancelled: false,
            detail: self
                .language
                .tr(
                    "Warmup complete. See the log for prepared and skipped entries.",
                    "Hazırlık tamamlandı. Hazırlanan ve atlanan kayıtlar günlükte.",
                )
                .into(),
        }))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // The UI normally keeps the launcher open while it owns a warm job.
        // On early teardown, the shader stage is the only single process.
        if self.stage == Stage::Shaders
            && let Some(child) = self.child.as_mut()
            && child.kill().is_ok()
        {
            let _ = child.wait();
        }
    }
}
