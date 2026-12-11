use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

fn main() {
    let source = "src/khyzro_env.tsv";
    println!("cargo:rerun-if-changed={source}");
    let mut index = BTreeMap::new();
    for line in std::fs::read_to_string(source).unwrap().lines() {
        let (legacy, canonical) = line.split_once('\t').expect("legacy and canonical names");
        assert!(legacy.starts_with("VICTORY_") || legacy.starts_with("AMERICAS_"));
        assert!(canonical.starts_with("KHYZRO_"));
        for name in [legacy, canonical] {
            assert!(name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'));
        }
        for name in [legacy, canonical] {
            assert!(index.insert(name.to_owned(), (canonical.to_owned(), legacy.to_owned())).is_none(), "duplicate environment name {name}");
        }
    }
    let mut output = String::from("const NAMES: &[(&str, &str, &str)] = &[\n");
    for (name, (canonical, legacy)) in index {
        writeln!(output, "    ({name:?}, {canonical:?}, {legacy:?}),").unwrap();
    }
    output.push_str("];\n");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("khyzro_env.rs"), output).unwrap();
}
