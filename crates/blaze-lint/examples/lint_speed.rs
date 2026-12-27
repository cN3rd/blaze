//! Lints every item of one file from its ZIR (`Units::plan_zir`, then `Units::lint_all_zir`), N
//! times with every rule on, and prints the bytes per second beside the lexer alone over the same
//! bytes (the floor) and their ratio.
//!
//! `lint_speed crates/blaze-lint/src/engine.rs 200` (the example `lint_speed` of blaze-lint,
//! built in release; the file is relative to the folder it starts in).
//!
//! Prints, for example:
//! `engine.rs: 98765 bytes, 214 units, 15 rules, 200 times`
//! `lex (floor)  412.3 MB/s`
//! `lint         131.0 MB/s  ratio 3.15  findings 57`

#![forbid(unsafe_code)]
use core::hint::black_box;
use std::{env, error::Error, fs, time::Instant};

use blaze_lint::{Findings, Rule, RuleSet, Scope, TestBits, Units, lex_floor, lint_file_imports};
use blaze_own::cap::Vec;
use blaze_zir::{Edition, Extensions, lower_file};

/// Seconds from `from` to now on the monotonic clock.
fn seconds_since(from: Instant) -> f64 {
    from.elapsed().as_secs_f64()
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: std::vec::Vec<_> = env::args().collect();
    let path = args.get(1).ok_or("lint_speed: give a .rs file, and how many times to lint it (default 100)")?;
    let times: u32 = match args.get(2).map(|n| n.parse::<u32>()) {
        None => 100,
        Some(Ok(n)) if n > 0 => n,
        Some(_) => return Err("lint_speed: the count must be a whole number above 0".into()),
    };
    let held = fs::read(path)?;
    let text = core::str::from_utf8(&held)?;
    let alloc = blaze_own::Heap::process().alloc();
    let zir = lower_file(text.as_bytes(), Edition::Edition2024, Extensions::NONE, alloc)
        .map_err(|error| format!("lint_speed: {path}: {error:?}"))?;
    let view = zir.view();
    let units = Units::plan_zir(view, alloc).map_err(|error| format!("lint_speed: {path}: {error:?}"))?;
    let file = Scope::file(TestBits::NONE, false, false);
    let mut found = Findings::new_in(alloc);
    let mut scopes = Vec::new();

    // Bounded: `times` turns.
    let start = Instant::now();
    let mut tokens = 0usize;
    for _ in 0..times {
        tokens = black_box(lex_floor(black_box(text)));
    }
    let lex = seconds_since(start);

    let mut findings = 0usize;
    let start = Instant::now();
    // Bounded: `times` turns, each one pass per unit.
    for _ in 0..times {
        found.clear();
        if let Err(error) = units.lint_all_zir(&RuleSet::ALL, black_box(view), file, alloc, &mut found, &mut scopes, |_| {}) {
            return Err(format!("lint_speed: {path}: {error:?}").into());
        }
        if let Err(error) = lint_file_imports(text, file, alloc, &mut found) {
            return Err(format!("lint_speed: {path}: imports: {error:?}").into());
        }
        findings = found.list.len();
    }
    let lint = seconds_since(start);

    if lex == 0.0 || lint == 0.0 {
        return Err("lint_speed: elapsed time below clock resolution, increase the count".into());
    }
    let bytes = f64::from(view.source_len) * f64::from(times);
    let name = path.rsplit('/').next().unwrap_or(path);
    println!("{name}: {} bytes, {} units, {} rules, {times} times", text.len(), units.list.len(), Rule::ALL.len());
    println!("lex (floor)  {:.1} MB/s  tokens {}", bytes / lex / 1e6, tokens);
    println!("lint         {:.1} MB/s  ratio {:.2}  findings {findings}", bytes / lint / 1e6, lint / lex);
    Ok(())
}
