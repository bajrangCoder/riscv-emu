//! Run the official riscv-tests built by scripts/build-riscv-tests.sh.
//!
//!   riscv-tests [build-dir] [filter]

use riscv_emu_core::{ExitReason, Machine, Status};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// v-env tests demand-page their whole image in, so give them room.
const MAX_STEPS: u64 = 50_000_000;

enum Outcome {
    Pass,
    Fail(String),
}

fn run(path: &PathBuf) -> Outcome {
    let image = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return Outcome::Fail(format!("read error: {e}")),
    };
    let mut m = Machine::new(16 << 20);
    if let Err(e) = m.load_image(&image) {
        return Outcome::Fail(format!("load error: {e}"));
    }
    if m.cpu.bus.tohost == 0 {
        return Outcome::Fail("no tohost symbol".into());
    }
    let ran = m.run(MAX_STEPS);
    match m.status {
        Status::Exited(ExitReason::Pass) => Outcome::Pass,
        Status::Exited(ExitReason::Fail(n)) => Outcome::Fail(format!("failed at TEST_CASE {n}")),
        Status::Exited(ExitReason::Fault(msg)) => Outcome::Fail(msg),
        Status::Exited(ExitReason::Reset) => Outcome::Fail("reset requested".into()),
        Status::Running => Outcome::Fail(format!("timeout after {ran} instructions (pc={:#x})", m.cpu.pc)),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().unwrap_or_else(|| "tests/riscv-tests/build".into()));
    let filter = args.next().unwrap_or_default();

    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_none() && p.is_file())
            .filter(|p| p.file_name().unwrap().to_string_lossy().contains(&filter))
            .collect(),
        Err(e) => {
            eprintln!(
                "cannot read {}: {e}\nrun `make riscv-tests` (or scripts/build-riscv-tests.sh) first",
                dir.display()
            );
            std::process::exit(2);
        }
    };
    files.sort();

    // suite -> (passed, total)
    let mut suites: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut failures = Vec::new();
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        // rv64ui-v-add -> "rv64ui-v"
        let suite = name.splitn(3, '-').take(2).collect::<Vec<_>>().join("-");
        let entry = suites.entry(suite).or_default();
        entry.1 += 1;
        match run(path) {
            Outcome::Pass => entry.0 += 1,
            Outcome::Fail(why) => failures.push((name, why)),
        }
    }

    for (name, why) in &failures {
        println!("\x1b[31mFAIL\x1b[0m {name:<28} {why}");
    }
    if !failures.is_empty() {
        println!();
    }
    let (mut pass, mut total) = (0, 0);
    for (suite, (p, t)) in &suites {
        let mark = if p == t { "\x1b[32m✔\x1b[0m" } else { "\x1b[31m✘\x1b[0m" };
        println!("{mark} {suite:<10} {p:>3}/{t}");
        pass += p;
        total += t;
    }
    println!("\n{pass}/{total} passed");
    std::process::exit(if pass == total { 0 } else { 1 });
}
