#![feature(register_tool, custom_inner_attributes)]
#![register_tool(blaze)]

mod support;

use support::guarded;
use blaze_own::{cap::Vec, testing::heap};
use blaze_zir::{Speculated, chunk_starts, join, speculate, split_top_level};

/// On every file of library/, joining speculative chunks gives the serial split.
#[test]
fn join_equals_split_on_library() -> Result<(), String> {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .ok_or("missing workspace root above blaze-zir")?;
    let root = workspace.join("library");
    let alloc = heap().alloc();
    let mut stack = guarded(Vec::<std::path::PathBuf>::new(), alloc);
    { stack.push(root.clone(), alloc) }
    let mut files = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = entry.path();
            if entry.file_type().map_err(|e| format!("{}: {e}", path.display()))?.is_dir() {
                { stack.push(path, alloc) }
            } else if path.extension().is_some_and(|it| it == "rs") {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let end = u32::try_from(text.len())
                    .map_err(|e| format!("{}: source length exceeds u32: {e}", path.display()))?;
                let want = { split_top_level(&text, alloc) };
                for count in [2, 7, 18] {
                    let starts = { chunk_starts(&text, count, alloc) };
                    let mut chunks = guarded(Vec::<Speculated<'_>>::new(), alloc);
                    {
                        chunks.reserve(starts.len(), alloc);
                        for (i, &start) in starts.iter().enumerate() {
                            let until = starts.get(i + 1).copied().unwrap_or(end);
                            chunks.push(speculate(&text, start, until, alloc), alloc);
                        }
                        assert_eq!(join(&text, &chunks, alloc).0[..], want[..], "{}", path.display());
                    }
                }
                files += 1;
            }
        }
    }
    assert!(files > 3000, "library/ under {} holds only {files} .rs files", root.display());
    Ok(())
}
