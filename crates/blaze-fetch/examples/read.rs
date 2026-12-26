//! Reads a fetched store: every unit of a lock's record loaded, opened by its
//! `SourceId` (verified once) and its `Cargo.toml`s read as borrowed slices; then one whole
//! record's files. Prints the time of each part.
//!
//! `read <Cargo.lock> <store folder> [whole=<crate name>]`

#![forbid(unsafe_code)]

use std::time::Instant;

use blaze_fetch::PackView;
use blaze_fetch::plan;
use blaze_manifest::lock::Lock;
use blaze_own::String as OwnString;
use blaze_text::Writes as _;

fn main() {
    let args: Vec<std::string::String> = std::env::args().collect();
    let (lock_path, store, whole) = match args.as_slice() {
        [_, lock_path, store] => (lock_path, store, None),
        [_, lock_path, store, whole] if whole.starts_with("whole=") => (lock_path, store, whole.strip_prefix("whole=")),
        _ => fail("usage: read <Cargo.lock> <store folder> [whole=<crate name>]"),
    };
    // An entry that takes no grant yet (a plain `fn main`): the run's memory is one frame
    // taken from the OS here and handed down.
    let frame = blaze_mem::Frame::with_reserve(1 << 36, blaze_mem::Tag::Other).unwrap_or_else(|e| fail(&format!("reserving entry frame: {e}")));
    let alloc = blaze_own::Alloc::of(&frame);
    let text = std::fs::read(lock_path).unwrap_or_else(|e| fail(&format!("reading {lock_path}: {e}")));
    let lock = Lock::read(&text, alloc).unwrap_or_else(|e| fail(&format!("{lock_path}: {e}")));
    let plan = plan::plan(&lock, alloc).unwrap_or_else(|e| fail(&shown(&e)));
    let records = std::path::Path::new(store).join("records");
    // Every record loaded and opened by its id: verified once, here.
    let started = Instant::now();
    let mut records_bytes = Vec::with_capacity(plan.units.len());
    let mut loaded_bytes = 0u64;
    for unit in plan.units.iter() {
        let path = records.join(format!("{:x}", unit.key()));
        let bytes = std::fs::read(&path).unwrap_or_else(|e| fail(&format!("{}: {e} ({})", path.display(), shown(unit))));
        loaded_bytes += bytes.len() as u64;
        records_bytes.push(bytes);
    }
    let loaded = started.elapsed();
    // `READ_PUT=1`: records this machine put, their digests not hashed again.
    let put = std::env::var_os("READ_PUT").is_some();
    let open = if put { PackView::open_source_put } else { PackView::open_source };
    println!("open: {}", if put { "open_source_put (form, rows and source; no hash)" } else { "open_source (BLAKE3 of every byte)" });
    let mut views = Vec::with_capacity(records_bytes.len());
    for (unit, bytes) in plan.units.iter().zip(&records_bytes) {
        let view = open(&unit.source(), bytes)
            .unwrap_or_else(|e| fail(&format!("{}: {}", shown(unit), shown(&e))));
        views.push(view);
    }
    let opened = started.elapsed();

    // Every `Cargo.toml`: a crate's at its top, a git commit's wherever its packages are.
    let mut manifests = 0usize;
    let mut manifest_bytes = 0u64;
    let mut touched = 0u64;
    for view in views.iter() {
        for entry in view.entries() {
            if entry.path == "Cargo.toml" || entry.path.ends_with("/Cargo.toml") {
                let bytes = entry.read_in(alloc).unwrap_or_else(|e| fail(&shown(&e)));
                manifests += 1;
                manifest_bytes += bytes.len() as u64;
                touched = touched.wrapping_add(bytes.iter().map(|b| u64::from(*b)).sum::<u64>());
            }
        }
    }
    let read = started.elapsed();
    let files: usize = views.iter().map(|v| v.len()).sum();
    println!(
        "units: {} records loaded ({:.1} MiB) in {:.1} ms; opened by their ids, each verified once, at {:.1} ms; {files} files listed",
        views.len(),
        loaded_bytes as f64 / (1 << 20) as f64,
        loaded.as_secs_f64() * 1e3,
        opened.as_secs_f64() * 1e3
    );
    println!(
        "manifests: {manifests} Cargo.toml read in place ({:.1} KiB) in {:.2} ms after the opens; {:.1} ms in all (byte sum {touched})",
        manifest_bytes as f64 / 1024.0,
        (read - opened).as_secs_f64() * 1e3,
        read.as_secs_f64() * 1e3
    );
    if let Some(name) = whole {
        // `whole=largest`: the crate of the largest record.
        let largest = (0..records_bytes.len()).filter(|at| matches!(plan.units[*at], plan::Unit::Crate { .. })).max_by_key(|at| records_bytes[*at].len());
        let found = if name == "largest" {
            largest
        } else {
            plan.units.iter().position(|u| matches!(u, plan::Unit::Crate { name: n, .. } if *n == name))
        };
        let Some(at) = found else {
            fail(&format!("no crate {name} in the lock"));
        };
        let unit = &plan.units[at];
        let started = Instant::now();
        let path = records.join(format!("{:x}", unit.key()));
        let bytes = std::fs::read(&path).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())));
        let view = PackView::open_source(&unit.source(), &bytes).unwrap_or_else(|e| fail(&shown(&e)));
        let opened = started.elapsed();
        let mut sum = 0u64;
        let mut bytes = 0u64;
        for entry in view.entries() {
            let file_bytes = entry.read_in(alloc).unwrap_or_else(|e| fail(&shown(&e)));
            bytes += file_bytes.len() as u64;
            sum = sum.wrapping_add(file_bytes.iter().map(|b| u64::from(*b)).sum::<u64>());
        }
        let all = started.elapsed();
        println!(
            "whole: {}: {} files, {:.1} MiB, opened (verified) in {:.1} ms, every byte read in place by {:.1} ms ({:.2} GB/s over the files; byte sum {sum})",
            shown(unit),
            view.len(),
            bytes as f64 / (1 << 20) as f64,
            opened.as_secs_f64() * 1e3,
            all.as_secs_f64() * 1e3,
            bytes as f64 / (all - opened).as_secs_f64().max(1e-9) / 1e9
        );
    }
}

fn shown<T: blaze_text::Show>(value: &T) -> std::string::String {
    let mut out = OwnString::new_in(std::alloc::Global);
    out.show(value);
    out.as_str().to_owned()
}

fn fail(why: &str) -> ! {
    eprintln!("read: {why}");
    std::process::exit(1);
}
