//! Paths, root confinement, canonical read ordering, and digests.

use alloc::string::String;
use alloc::vec::Vec;

use crate::{
    Digest, Glob, Limits, Mount, Mounts, Outside, PathError, ReadList, ReadListOpts, RelPath, Root,
    RootId, RootKind, Roots, Seen, Unmounted, normalize_into,
};

#[test]
fn double_stars_are_wildcards_only_outside_escapes_and_classes() {
    for (pattern, name) in [(r"\**", "*name"), ("[**]", "*"), ("[!][:alpha:]**]", "4")] {
        let Ok(glob) = Glob::new(pattern) else { panic!("invalid glob {pattern}") };
        let Ok(path) = RelPath::new(name, 64) else { panic!("invalid path {name}") };
        assert!(glob.matches(path), "{pattern} against {name}");
    }
    for pattern in [r"\\**", r"\***", "[**]**", "[]**]x**", "[a-z]**"] {
        assert!(matches!(Glob::new(pattern), Err(crate::GlobError::MixedDoubleStar)));
    }
}

#[test]
fn anchored_globs_agree_with_path_patterns_at_component_boundaries() {
    for pattern in ["*", "*é", "*/x", "*é/x", "**/é", "**/é/x", "**", "é/x"] {
        let Ok(glob) = Glob::new(pattern) else { panic!("invalid glob {pattern}") };
        let Ok(oracle) = globset::GlobBuilder::new(pattern)
            .literal_separator(true)
            .backslash_escape(true)
            .build()
        else {
            panic!("invalid pattern {pattern}")
        };
        let oracle = oracle.compile_matcher();
        for name in ["", "x", "é", "aé", "é/x", "aé/x", "a/é", "a/é/x", "a/b/é/x", "a/b/x"] {
            let Ok(path) = RelPath::new(name, 64) else { panic!("invalid path {name}") };
            assert_eq!(
                glob.matches(path),
                !name.is_empty() && oracle.is_match(name),
                "{pattern} against {name}"
            );
        }
    }
}

#[test]
fn path_globs_keep_separator_case_and_trailing_globstar_rules() {
    let path = |name| RelPath::new(name, 256).expect("valid relative path");
    let Ok(single) = Glob::new("src/*.rs") else { panic!("valid glob") };
    assert!(single.matches(path("src/main.rs")));
    assert!(!single.matches(path("src/nested/main.rs")));
    assert!(!single.matches(path("SRC/main.rs")));

    let Ok(recursive) = Glob::new("src/**") else { panic!("valid globstar") };
    assert!(!recursive.matches(path("src")));
    assert!(recursive.matches(path("src/nested/main.rs")));
    assert!(recursive.reaches(path("src/nested")));
    assert!(!recursive.reaches(path("other")));
}

#[test]
fn read_list_checks_confinement_and_canonical_digest() {
    let globs = [Glob::new("src/**").expect("glob")];
    let roots = [
        Root { name: "pkg", kind: RootKind::Package { globs: &globs } },
        Root { name: "tree", kind: RootKind::Tree { tree: Digest([1; 32]) } },
        Root { name: "out", kind: RootKind::Output },
    ];
    let roots = Roots::new(&roots).expect("roots");
    let listing = Seen::Listing { digest: Digest([2; 32]) };
    let file = Seen::File { digest: Digest([3; 32]), len: 8 };
    let reads = [
        (RootId(1), "z", file),
        (RootId(0), "src", Seen::Dir),
        (RootId(0), "src/a.rs", file),
        (RootId(0), "src", listing),
        (RootId(1), "z", file),
    ];
    let checked = |reads: Vec<_>| {
        let mut list = ReadList::new(ReadListOpts { limits: Limits::SHIPPED });
        for (root, path, seen) in reads {
            list.push(root, RelPath::new(path, 4096).expect("path"), seen).expect("push");
        }
        list.under(&roots).expect("admitted")
    };
    let forward = checked(reads.to_vec());
    let reverse = checked(reads.into_iter().rev().collect());
    assert_eq!(forward.digest(), reverse.digest());
    assert!(forward.entries().map(|e| (e.root.0, e.path.as_str(), e.seen)).eq([
        (0, "src", listing),
        (0, "src/a.rs", file),
        (1, "z", file)
    ]));
    for (root, path, seen, expected) in [
        (RootId(0), "other.rs", file, Outside::NotDeclared { root: RootId(0) }),
        (RootId(0), "other", Seen::Absent, Outside::NotDeclared { root: RootId(0) }),
        (RootId(0), "other", Seen::Dir, Outside::NotDeclared { root: RootId(0) }),
        (RootId(2), "src/a.rs", file, Outside::OutputRead { root: RootId(2) }),
        (RootId(3), "src/a.rs", file, Outside::UnknownRoot { root: RootId(3) }),
    ] {
        let mut list = ReadList::new(ReadListOpts { limits: Limits::SHIPPED });
        list.push(root, RelPath::new(path, 4096).expect("path"), seen).expect("push");
        let refused = list.under(&roots).err().expect("refused");
        assert_eq!(refused.why(), expected);
        assert_eq!(refused.entry().path.as_str(), path);
    }
}

#[test]
fn paths_have_one_spelling() {
    assert_eq!(RelPath::new("a/b", 64).map(RelPath::as_str), Ok("a/b"));
    assert_eq!(RelPath::new("/a", 64), Err(PathError::Absolute));
    assert_eq!(RelPath::new("a//b", 64), Err(PathError::EmptySegment));
    assert_eq!(RelPath::new("a/", 64), Err(PathError::EmptySegment));
    assert_eq!(RelPath::new("a/../b", 64), Err(PathError::DotSegment));
    assert_eq!(RelPath::new("abcd", 3), Err(PathError::TooLong { most: 3 }));
    let invalid = RelPath::from_bytes(b"a\xff", 64).map(|_| ());
    assert!(
        matches!(invalid, Err(PathError::NotUtf8(cause)) if cause.valid_up_to() == 1 && cause.error_len() == Some(1))
    );
    let mut out = Vec::new();
    assert!(matches!(normalize_into(b"a\xff", 64, &mut out), Err(PathError::NotUtf8(_))));
    assert!(matches!(
        Mounts::NONE.resolve(b"a\xff", 64, &mut out),
        Err(Unmounted::Path(PathError::NotUtf8(_)))
    ));
    assert_eq!(normalize_into(b"a/./b//c/../d", 64, &mut out), Ok(()));
    assert_eq!(out.as_slice(), b"a/b/d");
    assert!(matches!(normalize_into(b"a/../..", 64, &mut out), Err(PathError::Escapes)));
}

#[test]
fn mounts_resolve_by_the_longest_spelling_and_refuse_an_escape() {
    let Ok(glob) = Glob::new("**") else { panic!("invalid glob") };
    let globs = [glob];
    let list = [
        Root { name: "workspace", kind: RootKind::Package { globs: &globs } },
        Root { name: "member", kind: RootKind::Tree { tree: Digest([2; 32]) } },
        Root { name: "out", kind: RootKind::Output },
    ];
    let Ok(roots) = Roots::new(&list) else { panic!("invalid workspace roots") };
    let mounts = [
        Mount { spelling: b"/workspace", root: RootId(0) },
        Mount { spelling: b"/workspace/member", root: RootId(1) },
        Mount { spelling: b"/out", root: RootId(2) },
    ];
    let Ok(mounts) = Mounts::new(&mounts, Some(b"/workspace/member"), &roots) else {
        panic!("invalid workspace mounts")
    };
    let mut out = Vec::new();
    assert_eq!(mounts.resolve(b"/workspace/member/src/lib.rs", 64, &mut out), Ok(RootId(1)));
    assert_eq!(out.as_slice(), b"src/lib.rs");
    assert_eq!(mounts.resolve(b"abi/../Cargo.toml", 64, &mut out), Ok(RootId(1)));
    assert_eq!(out.as_slice(), b"Cargo.toml");
    assert_eq!(mounts.resolve(b"../Cargo.lock", 64, &mut out), Ok(RootId(0)));
    assert_eq!(out.as_slice(), b"Cargo.lock");
    assert_eq!(mounts.resolve(b"/workspace", 64, &mut out), Ok(RootId(0)));
    assert_eq!(out.as_slice(), b"");
    assert_eq!(mounts.resolve(b"/workspacex/a", 64, &mut out), Err(Unmounted::Outside));
    assert_eq!(mounts.resolve(b"/etc/passwd", 64, &mut out), Err(Unmounted::Outside));
    assert_eq!(
        mounts.resolve(b"../../../etc/passwd", 64, &mut out),
        Err(Unmounted::Path(PathError::Escapes))
    );
}

#[test]
fn globs_match_by_segments() {
    let path = |p| match RelPath::new(p, 64) {
        Ok(path) => path,
        Err(err) => panic!("invalid path {p}: {err:?}"),
    };
    let Ok(g) = Glob::new("src/**/*.rs") else { panic!("invalid recursive glob") };
    assert!(g.matches(path("src/lib.rs")));
    assert!(g.matches(path("src/a/b/c.rs")));
    assert!(!g.matches(path("src/a/b/c.txt")));
    assert!(!g.matches(path("other/lib.rs")));
    assert!(g.reaches(path("src/a")));
    assert!(!g.reaches(path("other")));
    assert!(matches!(Glob::new("a**"), Err(crate::GlobError::MixedDoubleStar)));
    assert!(matches!(Glob::new("../x"), Err(crate::GlobError::NotRelative)));
    // Classes match path components; an unclosed class is refused.
    let Ok(class) = Glob::new("src/[ab].rs") else { panic!("invalid class glob") };
    assert!(class.matches(path("src/b.rs")));
    assert!(matches!(Glob::new("src/[ab.rs"), Err(crate::GlobError::Pattern(_))));
    assert!(matches!(Glob::new(""), Err(crate::GlobError::Empty)));
}

#[test]
fn roots_and_read_list_handle_more_than_255_roots_and_enforce_cap() {
    let Ok(glob) = Glob::new("**") else { panic!("glob") };
    let globs = [glob];
    let mut list = Vec::with_capacity(300);
    let mut spellings = Vec::<String>::with_capacity(300);
    for idx in 0..298usize {
        list.push(Root {
            name: "tree",
            kind: RootKind::Tree { tree: Digest([u8::try_from(idx & 0xff).unwrap_or(0); 32]) },
        });
        let mut s = String::with_capacity(13);
        s.push_str("/sysroot/d");
        let digits = [
            b'0' + u8::try_from((idx / 100) % 10).unwrap_or(0),
            b'0' + u8::try_from((idx / 10) % 10).unwrap_or(0),
            b'0' + u8::try_from(idx % 10).unwrap_or(0),
        ];
        if let Ok(tail) = core::str::from_utf8(&digits) {
            s.push_str(tail);
        }
        spellings.push(s);
    }
    list.push(Root { name: "pkg", kind: RootKind::Package { globs: &globs } });
    spellings.push(String::from("/pkg"));
    list.push(Root { name: "out", kind: RootKind::Output });
    spellings.push(String::from("/out"));

    let roots = match Roots::new(list.as_slice()) {
        Ok(roots) => roots,
        Err(err) => panic!("300 roots must succeed: {err:?}"),
    };
    assert_eq!(roots.len(), 300);
    assert_eq!(roots.output(), Some(RootId(299)));
    assert_eq!(roots.iter().count(), 300);
    assert_eq!(roots.iter().nth(256).map(|(id, _)| id), Some(RootId(256)));
    assert_eq!(roots.iter().last().map(|(id, _)| id), Some(RootId(299)));

    // Roots::digest must not clamp root count at 255.
    let Ok(roots_256) = Roots::new(&list.as_slice()[..256]) else { panic!("256 roots") };
    let Ok(roots_257) = Roots::new(&list.as_slice()[..257]) else { panic!("257 roots") };
    assert_ne!(roots_256.digest(), roots_257.digest());
    assert_ne!(roots_257.digest(), roots.digest());

    let mut mount_list = Vec::with_capacity(spellings.len());
    for (at, spelling) in spellings.iter().enumerate() {
        let Ok(id) = RootId::from_index(at) else { panic!("valid root id") };
        mount_list.push(Mount { spelling: spelling.as_str().as_bytes(), root: id });
    }
    let mounts = match Mounts::new(mount_list.as_slice(), Some(b"/pkg"), &roots) {
        Ok(mounts) => mounts,
        Err(err) => panic!("300 mounts must succeed: {err:?}"),
    };
    let mut rel = Vec::new();
    assert_eq!(mounts.resolve(b"/sysroot/d256/stdio.h", 4096, &mut rel), Ok(RootId(256)));
    assert_eq!(rel.as_slice(), b"stdio.h");
    assert_eq!(mounts.resolve(b"/sysroot/d297/limits.h", 4096, &mut rel), Ok(RootId(297)));
    assert_eq!(rel.as_slice(), b"limits.h");
    mount_list[299].spelling = spellings[255].as_str().as_bytes();
    assert_eq!(
        Mounts::new(mount_list.as_slice(), None, &roots),
        Err(crate::MountsError::Twice { first: 255, second: 299 })
    );
    // A duplicate inside the second block precedes the cross-block collision.
    mount_list[258].spelling = spellings[256].as_str().as_bytes();
    assert_eq!(
        Mounts::new(mount_list.as_slice(), None, &roots),
        Err(crate::MountsError::Twice { first: 256, second: 258 })
    );

    // Checked::digest must distinguish RootId(0) from RootId(256) (no u8 truncation).
    let file = Seen::File { digest: Digest([9; 32]), len: 42 };
    let Ok(path) = RelPath::new("stdio.h", 4096) else { panic!("rel") };
    let mut read_a = ReadList::new(ReadListOpts { limits: Limits::SHIPPED });
    assert_eq!(read_a.push(RootId(0), path, file), Ok(()), "push 0");
    let Ok(checked_a) = read_a.under(&roots) else { panic!("under 0") };
    let mut read_b = ReadList::new(ReadListOpts { limits: Limits::SHIPPED });
    assert_eq!(read_b.push(RootId(256), path, file), Ok(()), "push 256");
    let Ok(checked_b) = read_b.under(&roots) else { panic!("under 256") };
    assert_ne!(checked_a.digest(), checked_b.digest());

    // Negative control: MOST_ROOTS + 1 must fail cleanly with RootsError::TooMany.
    assert_eq!(
        RootId::from_index(crate::MOST_ROOTS),
        Err(crate::RootsError::TooMany { most: crate::MOST_ROOTS })
    );
    let mut over = Vec::with_capacity(crate::MOST_ROOTS + 1);
    for _ in 0..=crate::MOST_ROOTS {
        over.push(Root { name: "t", kind: RootKind::Tree { tree: Digest([0; 32]) } });
    }
    assert_eq!(
        Roots::new(over.as_slice()),
        Err(crate::RootsError::TooMany { most: crate::MOST_ROOTS })
    );
}

#[test]
fn mounts_validate_cwd_once_and_report_the_first_duplicate_in_input_order() {
    assert_eq!(
        Mounts::new(&[], Some(b"/bad/.."), &Roots::NONE),
        Err(crate::MountsError::Spelling { at: 0 })
    );
    let list = [
        Root { name: "base", kind: RootKind::Tree { tree: Digest([1; 32]) } },
        Root { name: "nested", kind: RootKind::Tree { tree: Digest([2; 32]) } },
    ];
    let Ok(roots) = Roots::new(&list) else { panic!("invalid nested roots") };
    let paths: [&[u8]; 18] = [
        b"/z", b"/", b"/ab", b"/a", b"/e", b"/g", b"/h", b"/i", b"/j", b"/k", b"/l", b"/m", b"/n",
        b"/o", b"/p", b"/q", b"/r", b"/s",
    ];
    let mut entries = paths.map(|spelling| Mount { spelling, root: RootId(0) });
    entries[3].root = RootId(1);
    let Ok(mounts) = Mounts::new(&entries, Some(b"/"), &roots) else { panic!("invalid mounts") };
    assert_eq!(mounts.spelling_of(RootId(0)), Some(&b"/z"[..]));
    let mut out = Vec::new();
    assert_eq!(mounts.resolve(b"//a/b/../", 0, &mut out), Ok(RootId(1)));
    assert!(out.is_empty());
    assert_eq!(mounts.resolve(b"abc/", 3, &mut out), Ok(RootId(0)));
    assert_eq!(out.as_slice(), b"abc");
    entries[15].spelling = b"/z";
    entries[16].spelling = b"/a";
    entries[17].spelling = b"/bad/";
    assert_eq!(
        Mounts::new(&entries, None, &roots),
        Err(crate::MountsError::Twice { first: 0, second: 15 })
    );
}

#[test]
fn read_list_enforces_local_path_limit_and_reclaims_duplicate_text() {
    let limits = Limits { most_entries: 6, most_path: 2, most_text: 5 };
    let mut list = ReadList::new(ReadListOpts { limits });
    let id = RootId(0);
    let Ok(long) = RelPath::new("abc", 8) else { panic!("invalid long path") };
    assert_eq!(list.push(id, long, Seen::Absent), Err(crate::Full::Text { most: 2 }));
    assert!(list.is_empty());
    let trees = [Root { name: "tree", kind: RootKind::Tree { tree: Digest([3; 32]) } }];
    let Ok(roots) = Roots::new(&trees) else { panic!("invalid tree roots") };
    for name in ["z", "z", "", "é", "a"] {
        let Ok(path) = RelPath::new(name, 2) else { panic!("invalid path {name}") };
        assert_eq!(list.push(id, path, Seen::Dir), Ok(()));
    }
    let Ok(checked) = list.under(&roots) else { panic!("initial reads refused") };
    let mut list = checked.into_list();
    assert!(list.entries().map(|e| e.path.as_str()).eq(["", "a", "z", "é"]));
    let Ok(b) = RelPath::new("b", 2) else { panic!("invalid path b") };
    let Ok(c) = RelPath::new("c", 2) else { panic!("invalid path c") };
    assert_eq!(list.push(id, b, Seen::Dir), Ok(()));
    assert_eq!(list.push(id, c, Seen::Dir), Err(crate::Full::Text { most: 5 }));
    let Ok(checked) = list.under(&roots) else { panic!("compacted reads refused") };
    assert!(checked.entries().map(|e| e.path.as_str()).eq(["", "a", "b", "z", "é"]));
}

#[test]
fn later_conflict_returns_even_the_duplicates_skipped_during_compaction() {
    let trees = [Root { name: "tree", kind: RootKind::Tree { tree: Digest([3; 32]) } }];
    let Ok(roots) = Roots::new(&trees) else { panic!("invalid tree roots") };
    let mut list = ReadList::new(ReadListOpts { limits: Limits::SHIPPED });
    let root = RootId(0);
    let file = Seen::File { digest: Digest([7; 32]), len: 9 };
    let reads = [("a", Seen::Dir), ("a", Seen::Dir), ("b", file), ("c", file), ("c", Seen::Absent)];
    for (name, seen) in reads {
        let Ok(path) = RelPath::new(name, 1) else { panic!("invalid path {name}") };
        assert_eq!(list.push(root, path, seen), Ok(()));
    }
    let refused = match list.under(&roots) {
        Ok(_) => panic!("a file and an absence at c must conflict"),
        Err(refused) => refused,
    };
    assert_eq!(refused.why(), Outside::Moved { root });
    let Ok(path) = RelPath::new("c", 1) else { panic!("invalid path c") };
    assert_eq!(refused.entry(), crate::Entry { root, path, seen: Seen::Absent });
    let returned = refused.into_list();
    assert_eq!(returned.len(), reads.len());
    for (name, seen) in reads {
        let count = returned
            .entries()
            .filter(|e| e.root == root && e.path.as_str() == name && e.seen == seen)
            .count();
        assert_eq!(count, reads.iter().filter(|&&read| read == (name, seen)).count());
    }
}
