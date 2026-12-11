use std::env;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::env_keys::canonical;

pub(crate) const GAME_EXECUTABLE: &str = "game_scarlett_master.exe";
const NESTED_WORKSPACE: &str = "preparation/cool-fox-reference";
const PLAYER_RUNTIME: &str = "target/player-runtime/victory.exe";
const DEFAULT_KEYMAP: &str = r#"# Keyboard-to-controller mappings. Restart the game after editing.
# WASD moves, mouse and IJKL aim, and Z/C control the triggers.
Space     = A
Enter     = A
LShift    = LS
Q         = RB
F         = Y
R         = B
LCtrl     = B
Backspace = B
E         = X
X         = X
G         = Y
Tab       = LB
H         = RS
V         = RS
M         = View
Esc       = Menu
Up        = Up
Down      = Down
Left      = Left
Right     = Right

# Toggle vehicle mode when you enter or leave a vehicle.
"         = Arac
Arac: W     = RT
Arac: S     = LT
Arac: Space = RB
"#;

fn is_source_checkout(directory: &Path) -> bool {
    directory.join(".victory-root").is_file()
        || (directory.join("apps/victory/Cargo.toml").is_file()
            && directory.join("crates/victory-core/Cargo.toml").is_file())
}

fn is_source_build_output(directory: &Path) -> bool {
    directory.ancestors().skip(1).any(|parent| {
        parent.file_name() == Some(OsStr::new("target"))
            && parent.parent().is_some_and(is_source_checkout)
    })
}

fn resolve_root(start: &Path) -> Option<&Path> {
    start.ancestors().find(|directory| {
        is_source_checkout(directory)
            || is_local_installation(directory)
            || (directory.join("victory.exe").is_file() && !is_source_build_output(directory))
    })
}

pub(crate) fn is_local_installation(root: &Path) -> bool {
    let workspace = root.join(NESTED_WORKSPACE);
    !root.join("victory.exe").is_file()
        && (is_source_checkout(&workspace) || workspace.join(PLAYER_RUNTIME).is_file())
}

pub(crate) fn runtime_workspace(root: &Path) -> PathBuf {
    if is_local_installation(root) {
        root.join(NESTED_WORKSPACE)
    } else {
        root.to_path_buf()
    }
}

pub(crate) fn player_runtime(root: &Path) -> PathBuf {
    let packaged = root.join("victory.exe");
    if packaged.is_file() {
        return packaged;
    }
    let workspace = runtime_workspace(root);
    let player = workspace.join(PLAYER_RUNTIME);
    if workspace == root && !player.is_file() {
        return root.join("target/release/victory.exe");
    }
    player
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
    .find_map(resolve_root)
    .map(Path::to_path_buf)
}

fn local_app_data() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
}

pub(crate) fn launcher_data_dir(root: &Path) -> PathBuf {
    if is_local_installation(root) {
        root.join("baslatici")
    } else {
        local_app_data().join("Khyzro/Launcher")
    }
}

pub(crate) fn default_cache_directory(root: &Path) -> PathBuf {
    if is_local_installation(root) {
        root.join("preparation/revictory-bedroom/cache")
    } else {
        local_app_data().join("Khyzro/Victory/cache")
    }
}

pub(crate) fn default_runtime_data_directory(root: &Path) -> PathBuf {
    local_app_data().join(if is_local_installation(root) {
        "victory/comparison-cool-fox/data"
    } else {
        "Khyzro/Victory/data"
    })
}

pub(crate) fn default_shader_directory(root: &Path) -> Option<PathBuf> {
    let directory = if is_local_installation(root) {
        root.join("preparation/shader-replace")
    } else {
        root.join("shader-replace")
    };
    directory.is_dir().then_some(directory)
}

pub(crate) fn default_keymap_path(root: &Path) -> PathBuf {
    let bundled = root.join("tuslar.txt");
    if is_local_installation(root) || bundled.is_file() {
        bundled
    } else {
        launcher_data_dir(root).join("tuslar.txt")
    }
}

pub(crate) fn ensure_default_keymap(root: &Path) -> io::Result<()> {
    let user_dir = launcher_data_dir(root);
    let path = default_keymap_path(root);
    if path.parent() != Some(user_dir.as_path()) {
        return Ok(());
    }
    fs::create_dir_all(user_dir)?;
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(DEFAULT_KEYMAP.as_bytes()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn fidelityfx_directory(root: &Path) -> PathBuf {
    if is_local_installation(root) {
        root.join("baslatici/fidelityfx")
    } else {
        root.join("fidelityfx")
    }
}

pub(crate) fn detect_game_directory(root: &Path) -> Option<PathBuf> {
    if let Some(path) = [canonical("VICTORY_GAME_DIR"), "VICTORY_GAME_DIR"]
        .into_iter()
        .find_map(|key| env::var_os(key).filter(|path| !path.is_empty()))
    {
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
