use crate::{FileName, ok, some};

fn name(it: &str) -> FileName {
    some(FileName::new(it))
}

#[test]
fn file_names_and_joins_validate_the_same_components() {
    let base = name("base");
    for (text, why) in [
        ("file\0suffix", crate::JoinError::Nul),
        ("/file", crate::JoinError::Absolute),
        ("dir/../file", crate::JoinError::Parent),
        ("dir//file", crate::JoinError::EmptyPart),
        ("dir/./file", crate::JoinError::EmptyPart),
    ] {
        assert!(FileName::new(text).is_none());
        assert_eq!(base.join_text(text), Err(why));
    }
    assert_eq!(base.join(&name("dir/file")), Ok(name("base/dir/file")));
    for text in [r"..\file", r"\file", "C:/file", "C:file", "dir/file:stream"] {
        #[cfg(windows)]
        {
            assert!(FileName::new(text).is_none());
            assert_eq!(base.join_text(text), Err(crate::JoinError::WindowsSyntax));
        }
        #[cfg(not(windows))]
        assert_eq!(base.join_text(text), Ok(name(&format!("base/{text}"))));
    }
}

fn dir(what: &str) -> crate::temp::TempDir {
    crate::temp::TempDir::for_test(&format!("blaze-core-{what}-"))
}

#[test]
fn a_copied_mapping_reads_as_the_file_mapped() {
    let root = dir("mapping");
    for len in [0, 1, 15, 16, 17, 31, 4097] {
        let bytes: Vec<u8> = (0..len).map(|at| (at * 7 + 3) as u8).collect();
        let path = root.join(len.to_string());
        ok(std::fs::write(&path, &bytes));
        let file = ok(crate::fs::map(&path));
        let copied = crate::Mapping::copy(&bytes);
        assert_eq!(file.bytes(), bytes);
        assert_eq!(copied.bytes(), bytes);
        assert_eq!(copied.bytes().as_ptr().align_offset(16), 0);
        assert_eq!(file, copied);
        assert!(!file.same(&copied) && file.same(&file.clone()));
    }
}
