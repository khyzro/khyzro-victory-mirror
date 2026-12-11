use std::path::{Path, PathBuf};

fn main() {
    let launcher =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("launcher directory"));
    let root = launcher.parent().expect("launcher workspace");
    const REGISTRY: &str = "crates/victory-core/src/khyzro_env.tsv";
    let locations = [
        root.join(REGISTRY),
        root.join("preparation/cool-fox-reference").join(REGISTRY),
    ];
    let registry = locations
        .iter()
        .find(|path| path.is_file())
        .expect("KHYZRO environment registry is missing from the runtime workspace");
    println!("cargo:rerun-if-changed={}", registry.display());
    println!("cargo:rustc-env=KHYZRO_ENV_REGISTRY={}", registry.display());

    if Path::new("assets").is_dir() {
        println!("cargo:rerun-if-changed=assets");
    }
    for (name, file) in [
        ("khyzro_window_icon", "assets/khyzro.png"),
        ("khyzro_hero_art", "assets/coast.jpg"),
    ] {
        println!("cargo:rustc-check-cfg=cfg({name})");
        if Path::new(file).is_file() {
            println!("cargo:rustc-cfg={name}");
        }
    }
    if Path::new("launcher.rc").is_file() && Path::new("assets/khyzro.ico").is_file() {
        println!("cargo:rerun-if-changed=launcher.rc");
        embed_resource::compile_for("launcher.rc", ["khyzro-launcher"], embed_resource::NONE)
            .manifest_required()
            .expect("could not embed Khyzro Launcher resources");
    }
}
