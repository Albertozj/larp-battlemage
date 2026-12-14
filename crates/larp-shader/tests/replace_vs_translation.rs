//! Replacement programs (`shaders/replace/<hash>.compute.hlsl`) against the translations they
//! replace, on the host GPU, without the game: for a program described in
//! `replace_vs_translation/programs.rs`, this tree's translation of the console container and
//! the other DXIL each run every case once, under the translation's root signature
//! (`Host::root_signature_for`), on their own copies of the same seeded view heap, table lists
//! and views; then every unordered view is compared dword for dword, and the first differences
//! are named (view, texel or byte, both values). A difference passes only where the program's
//! model says the console itself may give the other value.
//!
//! What to run (all `#[ignore]`d: they need a D3D12 device with Shader Model 6.6, and the
//! console containers, which are title data and not in the repository):
//!
//! ```text
//! set LARP_CONTAINERS=<folder of <hash>.cdxil or <hash>.bin>
//! cargo test -p larp-shader --test replace_vs_translation replacement_0c028454b58543f0 -- --ignored --nocapture
//! ```
//!
//! - `replacement_<hash>`: the replacement as the build made it (`target/shader-replace`, its
//!   `intel/` build on an Intel card), or else its source compiled here with the build's flags;
//!   `LARP_REPLACE_DXIL=<file>` sets any other DXIL against the translation instead (an older
//!   translation dumped with `LARP_EMIT_DUMP`, a replacement built elsewhere).
//! - `replacement_named`: the same for the program `LARP_HASH` names.
//! - `translation_matches_itself`, `mutants_are_caught`: that the harness passes what is the
//!   same and fails what is not.
//!
//! `LARP_WARP=1` runs on WARP; `LARP_HOST_MAX_WAVE` and `LARP_HOST_INTEL` translate for another
//! host than the device's; `LARP_D3D12_DEBUG=1` says why a pipeline is refused;
//! `LARP_MODEL_DEBUG=1` lists the inputs of a model's place where the translation is not the
//! model; `LARP_DUMP_DIR=<folder>` writes both programs' DXIL and each case's inputs and both
//! runs' unordered views there, for a look outside the harness.

#![cfg(windows)]

#[path = "replace_vs_translation/harness.rs"]
mod harness;
#[path = "replace_vs_translation/programs.rs"]
mod programs;

use std::sync::{Mutex, MutexGuard};

use harness::{Stand, check, compile, describe, digested, print, replacement, repo, scratch, translate};

/// One device at a time (the translator's host switches are global too).
static GPU: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn stand() -> Stand {
    let stand = Stand::new().unwrap_or_else(|e| panic!("no D3D12 device for the harness: {e}"));
    eprintln!("device: {}", stand.adapter);
    stand
}

fn replacement_matches(hash: &str) {
    let _gpu = lock();
    let stand = stand();
    let prog = programs::named(hash);
    let shader = translate(&prog).unwrap_or_else(|e| panic!("{e}"));
    eprintln!("translation: {}", describe(&shader));
    let (other, from) = replacement(hash, stand.intel).unwrap_or_else(|e| panic!("{e}"));
    let reports = check(&stand, &prog, &shader, &other, &from).unwrap_or_else(|e| panic!("{e}"));
    let failed = print(&prog, &from, &reports);
    assert!(!failed, "{hash}: the views of {from} differ from the translation's (above)");
}

#[test]
#[ignore = "requires a D3D12 device"]
fn replacement_eae3498e6553afa8() {
    replacement_matches("eae3498e6553afa8");
}

#[test]
#[ignore = "requires a D3D12 device"]
fn replacement_0c028454b58543f0() {
    replacement_matches("0c028454b58543f0");
}

#[test]
#[ignore = "requires a D3D12 device"]
fn replacement_fd46520032208bed() {
    replacement_matches("fd46520032208bed");
}

/// The program `LARP_HASH` names (one described in `programs.rs`).
#[test]
#[ignore = "requires a D3D12 device"]
fn replacement_named() {
    let hash = std::env::var("LARP_HASH").expect("LARP_HASH names the program");
    replacement_matches(hash.trim());
}

/// Every described program's translation against itself passes, and writes: the harness runs
/// the program (a description that leaves it writing nothing compares nothing) and finds two
/// runs of one program the same (no difference from the harness or from the program's own
/// order of work).
#[test]
#[ignore = "requires a D3D12 device"]
fn translation_matches_itself() {
    let _gpu = lock();
    let stand = stand();
    let mut failed = Vec::new();
    for prog in programs::all() {
        let shader = translate(&prog).unwrap_or_else(|e| panic!("{e}"));
        eprintln!("translation of {}: {}", prog.hash, describe(&shader));
        let reports =
            check(&stand, &prog, &shader, &shader.dxil, "the translation itself").unwrap_or_else(|e| panic!("{e}"));
        if print(&prog, "the translation itself", &reports) {
            failed.push(format!("{}: differs from itself", prog.hash));
        }
        let written: usize = reports.iter().flat_map(|r| &r.views).map(|v| v.written).sum();
        if written == 0 {
            failed.push(format!("{}: no case wrote a dword", prog.hash));
        }
        for r in &reports {
            if let Some((n, agree, _)) = r.model
                && agree != n
            {
                eprintln!(
                    "  note: {} {}: the translation gives the console model's word at {agree} of {n} places",
                    prog.hash, r.name
                );
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("; "));
}

/// Replacements with one constant or one rounding changed are told from the translation, at the
/// views the change reaches: the harness fails what differs. The last-bit mutants of 0c028454
/// and fd465200 are seen only by their sensitive cases (0c028454's boundary sweeps, fd465200's
/// modes 10-13): the other cases passed them.
#[test]
#[ignore = "requires a D3D12 device"]
fn mutants_are_caught() {
    // (program, name, text, changed text, the views it may change)
    let mutants: [(&str, &str, &str, &str, &[&str]); 5] = [
        (
            "eae3498e6553afa8",
            "last-bin-unstored",
            "if (thread < 25u && g_first_in != 0u) {",
            "if (thread < 24u && g_first_in != 0u) {",
            &["counts"],
        ),
        (
            "eae3498e6553afa8",
            "bin-10-as-11",
            "(b10 ? 15u : (cond ? 12u : 10u))",
            "(b10 ? 15u : (cond ? 12u : 11u))",
            &["counts"],
        ),
        (
            "0c028454b58543f0",
            "v568-unfused",
            "precise float v568 = mad(v566, v516, asfloat(r176.x));",
            "precise float v568m = v566 * v516; precise float v568 = v568m + asfloat(r176.x);",
            &["out", "tile words"],
        ),
        (
            "fd46520032208bed",
            "luminance-1-ulp",
            "precise float v761 = mad(asfloat(0x3D93A92Au), v755, v759);",
            "precise float v761x = mad(asfloat(0x3D93A92Au), v755, v759); precise float v761 = v761x * asfloat(0x3F800001u);",
            &["bins"],
        ),
        (
            "fd46520032208bed",
            "falloff-exp2-1-ulp",
            "precise float v659 = exp2(v658);",
            "precise float v659e = exp2(v658); precise float v659 = asfloat(asuint(v659e) + 1u);",
            &["bins"],
        ),
    ];
    let _gpu = lock();
    let stand = stand();
    let mut wrong = Vec::new();
    for (hash, name, from, to, reached) in mutants {
        let prog = programs::named(hash);
        let shader = translate(&prog).unwrap_or_else(|e| panic!("{e}"));
        let source = repo().join("shaders").join("replace").join(format!("{hash}.compute.hlsl"));
        let text = std::fs::read_to_string(&source).unwrap_or_else(|e| panic!("{}: {e}", source.display()));
        assert!(text.contains(from), "{}: no `{from}` to change", source.display());
        let dir = scratch().join("mutants").join(hash).join(name);
        let changed = dir.join(format!("{hash}.compute.hlsl"));
        let dxil = dir.join(format!("{hash}.compute.dxil"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&changed, text.replacen(from, to, 1)).unwrap();
        compile(&changed, &dxil).unwrap_or_else(|e| panic!("{e}"));
        let label = format!("mutant {name} ({from} -> {to})");
        let reports = check(&stand, &prog, &shader, &digested(std::fs::read(&dxil).unwrap()), &label)
            .unwrap_or_else(|e| panic!("{e}"));
        if !print(&prog, &label, &reports) {
            wrong.push(format!("{hash} {name} passed"));
        }
        for r in &reports {
            for v in r.views.iter().filter(|v| v.differing > 0 && !reached.contains(&v.name)) {
                wrong.push(format!("{hash} {name}, {}: view {} differs ({} dwords)", r.name, v.name, v.differing));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("; "));
}
