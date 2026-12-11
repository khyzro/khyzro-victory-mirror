use std::env;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const GAME_EXECUTABLE: &str = "game_scarlett_master.exe";

pub(crate) fn runtime_workspace(root: &Path) -> PathBuf {
    if root.join("Cargo.toml").is_file() && root.join("scripts/play.ps1").is_file() {
        return root.to_path_buf();
    }
    root.join("preparation/cool-fox-reference")
}

pub(crate) fn find_root() -> Option<PathBuf> {
    let executable = env::current_exe().ok();
    let working_directory = env::current_dir().ok();
    [
        executable.as_deref().and_then(Path::parent),
        working_directory.as_deref(),
    ]
    .into_iter()
    .flatten()
    .flat_map(Path::ancestors)
    .find(|directory| {
        directory.join("Americas-Runtime.ps1").is_file()
            && directory.join("Americas-SeriesX.cmd").is_file()
    })
    .map(Path::to_path_buf)
}

pub(crate) fn detect_game_directory(root: &Path) -> Option<PathBuf> {
    if let Some(path) = env::var_os("VICTORY_GAME_DIR").filter(|path| !path.is_empty()) {
        return Some(root.join(path));
    }

    [
        root.to_path_buf(),
        root.join("game"),
        PathBuf::from(r"C:\Games\GTA6PC"),
    ]
    .into_iter()
    .find(|directory| game_executable(directory).is_file())
}

pub(crate) fn game_executable(directory: &Path) -> PathBuf {
    directory.join(GAME_EXECUTABLE)
}

pub(crate) fn validate_game_directory(directory: &Path) -> io::Result<PathBuf> {
    let directory = std::path::absolute(directory)?;
    let exe = game_executable(&directory);
    if !exe.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a game executable file",
        ));
    }
    Ok(directory)
}

pub(crate) fn pick_game_directory(
    frame: &eframe::Frame,
    initial: Option<&Path>,
    title: &str,
) -> Option<PathBuf> {
    let mut picker = rfd::FileDialog::new().set_parent(frame).set_title(title);
    if let Some(directory) = initial.filter(|path| path.is_dir()) {
        picker = picker.set_directory(directory);
    }
    picker.pick_folder()
}
