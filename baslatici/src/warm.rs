use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use crate::env_keys::canonical;
use crate::i18n::Language;
use crate::launch::{Session, log_directory};
use crate::setup;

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
    session: Session,
    revisit_pipelines: bool,
    log_path: PathBuf,
    language: Language,
    began: Instant,
    stage: Stage,
    child: Option<Child>,
    cancelled: bool,
}

impl Job {
    pub(crate) fn start(
        root: &Path,
        session: Session,
        mode: Mode,
        language: Language,
    ) -> io::Result<Self> {
        // The CLI's completed-key list doesn't distinguish this PSO variant.
        let revisit_pipelines = [
            ("VICTORY_RT_PRESET", "nort-native60"),
            ("VICTORY_NATIVE60_TAA_SINGLE_TAP", "1"),
        ]
        .into_iter()
        .all(|(key, value)| {
            session
                .environment
                .get(canonical(key))
                .is_some_and(|v| v == value)
        });
        let stage = match mode {
            Mode::Cache => Stage::UsedPipelines,
            Mode::Full => Stage::Shaders,
        };
        let log_dir = log_directory(&setup::launcher_data_dir(root).join("logs/warm"), "warm")?;
        let log_path = log_dir.join("warm.log");
        let mut log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&log_path)?;
        writeln!(
            log,
            "{} {}",
            language.tr("Cache", "Önbellek"),
            session.cache_dir.display()
        )?;
        writeln!(
            log,
            "{} {}",
            language.tr("Runtime", "Oyun sürümü"),
            session.runner.display()
        )?;
        drop(log);

        let mut job = Self {
            session,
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
        let mut command = self.session.command();
        match stage {
            Stage::UsedPipelines => {
                command.args(["warm", "--used"]);
            }
            Stage::Shaders => {
                command.arg("shaders").arg(&self.session.game_dir);
            }
            Stage::AllPipelines => {
                command.arg("warm");
            }
        }
        if stage != Stage::Shaders && self.revisit_pipelines {
            command.arg("--again");
        }
        command
            .env_remove(canonical("VICTORY_PRESENT_TIMES"))
            .env_remove("VICTORY_PRESENT_TIMES")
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
