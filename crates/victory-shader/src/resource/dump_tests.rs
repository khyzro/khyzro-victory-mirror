//! Diagnostics: the console program of a saved container (`VICTORY_SHADER_SAVE`'s
//! `.cdxil`) as SSA text, with what its descriptors and scalar loads trace to.
//! `VICTORY_DUMP_CDXIL=<path> cargo test -p victory-shader dump_native -- --ignored --nocapture`

/// Diagnostics: translates a saved container as the game would and writes
/// the host DXIL (`VICTORY_TRANSLATE_CDXIL=<in>`, `VICTORY_TRANSLATE_OUT=<out>`),
/// for offline register counts (Radeon GPU Analyzer) under different
/// translator switches.
#[test]
#[ignore]
fn translate_to_file() {
    let (Some(input), Some(out)) = (victory_core::env::var_os("VICTORY_TRANSLATE_CDXIL"), victory_core::env::var_os("VICTORY_TRANSLATE_OUT")) else {
        return;
    };
    let bytes = std::fs::read(input).unwrap();
    // As in a run: the host's view heaps keep raw twins from 2^21 on
    // (`victory-gpu` `descriptor::host::RAW_TWINS`), unless asked not to.
    if victory_core::env::var_os("VICTORY_TRANSLATE_NO_TWINS").is_none() {
        crate::emit::set_raw_views(1 << 21);
    }
    // And an AMD card of wave 32 and 64, as the RX 6900 XT is
    // (`victory-gpu` `host.rs`), unless asked not to.
    if victory_core::env::var_os("VICTORY_TRANSLATE_NO_RDNA").is_none() {
        crate::emit::set_host_rdna(true);
    }
    let host = crate::emit::translate(&bytes).unwrap();
    std::fs::write(&out, &host.dxil).unwrap();
    println!("wrote {} bytes", host.dxil.len());
}

#[test]
#[ignore]
fn dump_native() {
    let Some(path) = victory_core::env::var_os("VICTORY_DUMP_CDXIL") else { return };
    let bytes = std::fs::read(path).unwrap();
    let c = crate::Container::parse(&bytes).unwrap();
    for native in crate::serialized_blit::programs(&c).unwrap() {
        println!("stage {:?}", native.stage);
        for (i, l) in native.layout.iter().enumerate() {
            println!("layout {i}: {l:?}");
        }
        for u in &native.used {
            println!("used {u:?}");
        }
        for w in crate::read_windows::of(&native) {
            println!("read window {w:?}");
        }
        let p = crate::spill::build(&native).unwrap();
        println!("inputs {:?}", p.inputs);
        let st = crate::structure::structure(&p);
        let res = super::track(&p, &native.layout, native.stage, st.as_ref().ok()).unwrap();
        println!("params {:?}", res.params);
        for (site, a) in &res.scalar {
            println!("scalar {site:?} {a:?}");
        }
        for d in &res.descriptors {
            println!("descriptor {:?} {:?} {:?}", d.site, d.role, d.source);
        }
        for (b, block) in p.blocks.iter().enumerate() {
            println!("block {b} @{:#x} preds {:?} exit {:?}", block.offset, block.preds, block.exit);
            for phi in &block.phis {
                println!("    phi {:?} {:?} <- {:?}", phi.reg, phi.value, phi.args);
            }
            for (i, inst) in block.insts.iter().enumerate() {
                let reads: Vec<String> = inst.reads.iter().map(|(r, v)| format!("{r:?}={}", v.0)).collect();
                let writes: Vec<String> = inst.writes.iter().map(|(r, v)| format!("{r:?}={}", v.0)).collect();
                println!("  {b}.{i}: {:56} w[{}] r[{}]", inst.machine.text(p.wave64), writes.join(" "), reads.join(" "));
            }
        }
    }
}
