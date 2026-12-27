//! The crate's tests: the digests and listing kept from the old crate, the record form, and the
//! fetch machine against a simulated origin (`sim`).

use crate::digest::{Algo, Blake3, Digest, DigestRefused, WeakAlgo};
use crate::tree::{self, Entry, Kind};
use alloc::alloc::Global;
use core::fmt::Write as _;

mod auth;
mod git_archive;
mod index;
mod local_step;
mod peer_race;
mod sim;
mod submodule;

pub(crate) fn append_entry(
    builder: &mut tar::Builder<alloc::vec::Vec<u8>>,
    path: &str,
    kind: tar::EntryType,
    bytes: &[u8],
    link: Option<&str>,
    mode: u32,
) {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(kind);
    header.set_size(bytes.len() as u64);
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    if let Some(target) = link {
        header.set_link_name(target).expect("valid test link");
    }
    header.set_cksum();
    builder.append_data(&mut header, path, bytes).expect("tar test entry");
}

pub(crate) fn make_crate(name: &str, version: &str, lib_rs: &[u8]) -> alloc::vec::Vec<u8> {
    use alloc::vec::Vec as OwnVec;

    let a = Global;
    let mut builder = tar::Builder::new(alloc::vec::Vec::new());
    let folder = alloc::format!("{}{}{}", name, "-", version);
    append_entry(&mut builder, folder.as_str(), tar::EntryType::Directory, &[], None, 0o755);
    let manifest_path = alloc::format!("{}{}", folder.as_str(), "/Cargo.toml");
    let manifest_body = alloc::format!(
        "{}{}{}{}{}",
        "[package]\nname = \"",
        name,
        "\"\nversion = \"",
        version,
        "\"\n"
    );
    append_entry(
        &mut builder,
        manifest_path.as_str(),
        tar::EntryType::Regular,
        manifest_body.as_bytes(),
        None,
        0o644,
    );
    let lib_path = alloc::format!("{}{}", folder.as_str(), "/src/lib.rs");
    append_entry(&mut builder, lib_path.as_str(), tar::EntryType::Regular, lib_rs, None, 0o644);
    let tar = builder.into_inner().expect("tar end");
    let mut gz = OwnVec::new();
    (|| -> std::io::Result<()> {
        use std::io::Write as _;
        let mut encoder =
            flate2::write::GzEncoder::new(alloc::vec::Vec::new(), flate2::Compression::fast());
        encoder.write_all(tar.as_slice())?;
        gz.extend_from_slice(&encoder.finish()?);
        Ok(())
    })()
    .expect("gzip");
    gz
}

pub(crate) fn renew_tar_checksum(header: &mut [u8]) {
    header[148..156].fill(b' ');
    let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    header[148..155].copy_from_slice(alloc::format!("{sum:07o}").as_bytes());
}

#[test]
fn stripped_tar_rejects_nonportable_paths_before_emitting_entries() {
    use crate::unpack::{Limits, TarGzError, UnpackError, stream_tar_gz_strip_first};
    use alloc::vec::Vec as OwnVec;

    let a = Global;
    for (path, kind, target) in [
        ("root/..\\escape", tar::EntryType::Regular, None),
        ("root/file/", tar::EntryType::Regular, None),
        ("root/link/", tar::EntryType::Symlink, Some("file")),
        ("root/link", tar::EntryType::Symlink, Some("..\\escape")),
    ] {
        let mut writer = tar::Builder::new(alloc::vec::Vec::new());
        append_entry(
            &mut writer,
            "root/link",
            kind,
            &[],
            target.map(|it| if it.contains('\\') { "file" } else { it }),
            0o644,
        );
        let mut tar = writer.into_inner().expect("tar end");
        // The writer requires a canonical path. Replace the name and renew the ustar checksum.
        let header = &mut tar.as_mut_slice()[..512];
        header[..path.len()].copy_from_slice(path.as_bytes());
        if let Some(target) = target {
            if target.contains('\\') {
                header[157..257].fill(0);
                header[157..157 + target.len()].copy_from_slice(target.as_bytes());
            }
        }
        renew_tar_checksum(header);
        let mut gz = OwnVec::new();
        (|| -> std::io::Result<()> {
            use std::io::Write as _;
            let mut encoder =
                flate2::write::GzEncoder::new(alloc::vec::Vec::new(), flate2::Compression::fast());
            encoder.write_all(tar.as_slice())?;
            gz.extend_from_slice(&encoder.finish()?);
            Ok(())
        })()
        .expect("gzip");
        let result = stream_tar_gz_strip_first(gz.as_slice(), &Limits::REAL, a, &mut |_| Err(()));
        assert!(
            matches!(result, Err(TarGzError::Unpack(UnpackError::Outside { .. }))),
            "{path:?}: {result:?}"
        );
    }
}

#[test]
fn tar_refuses_absolute_parent_symlink_traversal_and_oversized_metadata() {
    use crate::unpack::{Limits, TarGzError, UnpackError, stream_tar_gz_strip_first};
    use std::io::Write as _;

    let alloc = Global;
    let check = |tar: &[u8]| {
        let mut gzip =
            flate2::write::GzEncoder::new(alloc::vec::Vec::new(), flate2::Compression::fast());
        gzip.write_all(tar).expect("gzip archive");
        let archive = gzip.finish().expect("gzip trailer");
        let got =
            stream_tar_gz_strip_first(&archive, &Limits::REAL, alloc, &mut |_| Ok::<(), ()>(()));
        assert!(matches!(got, Err(TarGzError::Unpack(UnpackError::Outside { .. }))), "{got:?}");
    };

    for path in ["/root/escape", "root/../escape"] {
        let mut writer = tar::Builder::new(alloc::vec::Vec::new());
        append_entry(&mut writer, "root/ordinary", tar::EntryType::Regular, b"x", None, 0o644);
        let mut bytes = writer.into_inner().expect("tar end");
        let header = &mut bytes[..512];
        header[..100].fill(0);
        header[..path.len()].copy_from_slice(path.as_bytes());
        renew_tar_checksum(header);
        check(&bytes);
    }

    let mut writer = tar::Builder::new(alloc::vec::Vec::new());
    append_entry(&mut writer, "root/link", tar::EntryType::Symlink, &[], Some("file"), 0o644);
    append_entry(&mut writer, "root/link/child", tar::EntryType::Regular, b"x", None, 0o644);
    check(&writer.into_inner().expect("tar end"));

    let mut writer = tar::Builder::new(alloc::vec::Vec::new());
    append_entry(&mut writer, "root/meta", tar::EntryType::XHeader, &[b'a'; 65_537], None, 0o644);
    check(&writer.into_inner().expect("tar end"));
}

#[test]
fn stripped_tar_checks_pax_and_gnu_names_and_allows_directory_slashes() {
    use crate::unpack::{Limits, TarGzError, TarGzEvent, UnpackError, stream_tar_gz_strip_first};
    use alloc::vec::Vec as OwnVec;

    let a = Global;
    let mut writer = tar::Builder::new(alloc::vec::Vec::new());
    append_entry(&mut writer, "root/dir", tar::EntryType::Directory, &[], None, 0o755);
    append_entry(&mut writer, "root/dir/first", tar::EntryType::Regular, b"abc", None, 0o644);
    // A final component too long for ustar forces a pax path override.
    let path = alloc::format!("root/dir/{}", "x".repeat(120));
    append_entry(&mut writer, &path, tar::EntryType::Regular, b"x", None, 0o644);
    let original = writer.into_inner().expect("tar end");
    // Directory header, file header, then the first file's padded data block.
    let extension = 3 * 512;
    assert_eq!(original[extension + 156], b'L');
    for (gnu, slash) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut tar = original.clone();
        if !gnu {
            let mut n = path.len() + 7;
            let record = loop {
                let record = alloc::format!("{n} path={path}\n");
                if record.len() == n {
                    break record;
                };
                n = record.len();
            };
            let header = &mut tar.as_mut_slice()[extension..extension + 512];
            header[156] = b'x';
            header[124..136].copy_from_slice(alloc::format!("{:011o}\0", record.len()).as_bytes());
            renew_tar_checksum(header);
            let body = &mut tar.as_mut_slice()[extension + 512..extension + 1024];
            body.fill(0);
            body[..record.len()].copy_from_slice(record.as_bytes());
        }
        let start = tar.windows(path.len()).position(|s| s == path.as_bytes()).expect("long path");
        if slash {
            tar[start + path.len() - 1] = b'/';
        }
        let mut gz = OwnVec::new();
        (|| -> std::io::Result<()> {
            use std::io::Write as _;
            let mut encoder =
                flate2::write::GzEncoder::new(alloc::vec::Vec::new(), flate2::Compression::fast());
            encoder.write_all(tar.as_slice())?;
            gz.extend_from_slice(&encoder.finish()?);
            Ok(())
        })()
        .expect("gzip");
        use std::io::Read as _;
        let mut decoded = alloc::vec::Vec::new();
        flate2::read::GzDecoder::new(gz.as_slice())
            .read_to_end(&mut decoded)
            .expect("gzip round-trip");
        assert_eq!(decoded, tar, "archive bytes changed during gzip");
        let mut dirs = 0;
        let result = stream_tar_gz_strip_first(gz.as_slice(), &Limits::REAL, a, &mut |event| {
            if let TarGzEvent::Dir { path } = event {
                assert_eq!(path, "dir");
                dirs += 1;
            }
            Ok::<(), ()>(())
        });
        assert_eq!(dirs, 1);
        if slash {
            assert!(
                matches!(
                    result,
                    Err(TarGzError::Unpack(UnpackError::Outside { .. }))
                        | Err(TarGzError::Unpack(UnpackError::Tar(_))),
                ),
                "{result:?}"
            );
        } else {
            assert_eq!(
                result
                    .unwrap_or_else(|error| panic!("valid long path, gnu={gnu}: {error:?}"))
                    .files,
                2
            );
        }
    }
}

#[test]
fn digests_parse_and_print_as_algo_colon_hex() {
    let sha256 = Digest::of(Algo::Sha256, b"abc");
    assert_eq!(
        sha256.to_string(),
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(Digest::parse(&sha256.to_string()), Ok(sha256));
    assert_eq!(
        Digest::parse(&sha256.to_string().to_uppercase().replace("SHA256", "sha256")),
        Ok(sha256)
    );
    let sha512 = Digest::of(Algo::Sha512, b"abc");
    assert!(sha512.to_string().starts_with("sha512:ddaf35a193617aba"));
    assert_eq!(Digest::parse(&sha512.to_string()), Ok(sha512));
    let blake3 = Digest::of(Algo::Blake3, b"abc");
    assert_eq!(blake3.to_string(), format!("blake3:{}", Blake3::of(b"abc").hex()));
    assert_eq!(Digest::parse(&blake3.to_string()), Ok(blake3));
}

#[test]
fn digest_text_requires_exactly_two_hex_digits_per_byte() {
    for algo in Algo::ALL {
        let digest = Digest::of(algo, b"exact length");
        let text = alloc::format!("{digest}");
        let digits = algo.len() * 2;
        assert_eq!(Digest::parse(&text), Ok(digest));
        let short = &text[..text.len() - 1];
        assert_eq!(Digest::parse(short), Err(DigestRefused::Length { algo, digits: digits - 1 }));
        assert_eq!(
            Digest::parse(&alloc::format!("{text}0")),
            Err(DigestRefused::Length { algo, digits: digits + 1 })
        );
        assert_eq!(Digest::parse(&alloc::format!("{short}x")), Err(DigestRefused::NotHex { algo }));
    }
}

#[test]
fn weak_unknown_and_malformed_digests_are_refused_by_name() {
    let refused = |text: &str| Digest::parse(text).unwrap_err();
    assert_eq!(
        refused("md5:900150983cd24fb0d6963f7d28e17f72"),
        DigestRefused::Weak { algo: WeakAlgo::Md5 }
    );
    assert_eq!(
        refused("sha1:a9993e364706816aba3e25717850c26c9cd0d89d"),
        DigestRefused::Weak { algo: WeakAlgo::Sha1 }
    );
    assert_eq!(
        refused("SHA-1:a9993e364706816aba3e25717850c26c9cd0d89d"),
        DigestRefused::Weak { algo: WeakAlgo::Sha1 }
    );
    assert_eq!(refused("crc32:352441c2"), DigestRefused::Unknown);
    assert_eq!(refused("ba7816bf"), DigestRefused::NoAlgo);
    assert_eq!(refused("sha256:zz"), DigestRefused::NotHex { algo: Algo::Sha256 });
    assert_eq!(refused("sha256:ba78"), DigestRefused::Length { algo: Algo::Sha256, digits: 4 });
    assert!(refused("md5:00").to_string().contains("weak"));
}

#[test]
fn a_listing_is_sorted_and_refuses_escapes() {
    let entry = |path: &str, kind| Entry {
        path: path.to_owned(),
        kind,
        blake3: Blake3::of(path.as_bytes()),
        len: u64::try_from(path.len()).expect("path length"),
    };
    let mut one = [entry("b/c", Kind::File), entry("a", Kind::Exec), entry("b/a", Kind::Link)];
    let mut two = [entry("b/a", Kind::Link), entry("b/c", Kind::File), entry("a", Kind::Exec)];
    let listing = tree::listing(&mut one).unwrap();
    assert_eq!(listing, tree::listing(&mut two).unwrap());
    let text = String::from_utf8(listing.clone()).unwrap();
    let paths: Vec<_> = text.lines().skip(1).map(|it| it.rsplit(' ').next().unwrap()).collect();
    assert_eq!(paths, ["a", "b/a", "b/c"]);
    assert_eq!(tree::parse(&listing, Global).unwrap().len(), 3);
    for bad in ["../x", "/x", "a//b", ".git/config", "a\nb"] {
        assert!(tree::listing(&mut [entry(bad, Kind::File)]).is_err(), "{bad:?}");
    }
    assert!(tree::listing(&mut [entry("a", Kind::File), entry("a", Kind::File)]).is_err());
    assert!(tree::listing(&mut [entry("a", Kind::File), entry("a/b", Kind::File)]).is_err());
    // Case aside, as a case-insensitive disk sees them: `A` a link and `a/b` written through it.
    assert!(tree::listing(&mut [entry("A", Kind::Link), entry("a/b", Kind::File)]).is_err());
    assert!(
        tree::listing(&mut [entry("Readme", Kind::File), entry("README", Kind::File)]).is_err()
    );
    assert!(tree::listing(&mut [entry("x/.GIT/config", Kind::File)]).is_err());
    // One directory spelled two ways is one directory on a case-insensitive disk, ASCII or not,
    // and in either Unicode normal form.
    let twice = |a: &str, b: &str| {
        matches!(
            tree::listing(&mut [entry(a, Kind::File), entry(b, Kind::File)]),
            Err(tree::TreeRefused::Twice { .. })
        )
    };
    assert!(twice("Dir/a", "dir/b"));
    assert!(twice("src/Ä/a", "src/ä/b"));
    assert!(twice("\u{e9}/a", "e\u{301}/b"));
    assert!(twice("\u{c9}", "e\u{301}"));
    assert!(twice("\u{3a3}", "\u{3c2}"));
    assert!(twice("a", "a"));
    assert!(!twice("dir/a", "dir/b"));
    assert!(!twice("a/x", "b/x"));
    assert!(matches!(
        tree::listing(&mut [entry("\u{c4}", Kind::Link), entry("\u{e4}/b", Kind::File)]),
        Err(tree::TreeRefused::Under { .. })
    ));
    // A listing no `listing` writes is refused on read, the same rules over it.
    let hex = Blake3::of(b"x").hex();
    for bad in [
        format!("blaze tree 2\nfile {hex} 1 a\n"),
        format!("blaze tree 3\nlink {hex} 1 A\nfile {hex} 1 a/b\n"),
        format!("blaze tree 3\nfile {hex} 1 README\nfile {hex} 1 Readme\n"),
        format!("blaze tree 3\nfile {hex} 01 a\n"),
        format!("blaze tree 3\nfile {hex} a\n"),
    ] {
        assert!(tree::parse(bad.as_bytes(), Global).is_err(), "{bad:?}");
    }
    assert_eq!(
        tree::parse(format!("blaze tree 3\nfile {hex} 1 a b\n").as_bytes(), Global).unwrap()[0]
            .path,
        "a b"
    );
    let sub_listing = format!("blaze tree 3\nsubmodule {hex} 20 third_party/v8\n");
    let sub_parsed = tree::parse(sub_listing.as_bytes(), Global).unwrap();
    assert_eq!(sub_parsed.len(), 1);
    assert_eq!(sub_parsed[0].kind, Kind::Submodule);
    assert_eq!(sub_parsed[0].path, "third_party/v8");
}

#[test]
fn listing_and_parse_require_portable_components() {
    let blake3 = Blake3::of(b"");
    let hex = blake3.hex();
    for path in ["a\0b", "dir/a\\b", "C:/file", "c:file", "dir/D:/file", "dir/z:file"] {
        let entry = Entry { path: path.into(), kind: Kind::File, blake3, len: 0 };
        assert!(matches!(tree::listing(&mut [entry]), Err(tree::TreeRefused::Path { .. })));
        let bytes = alloc::format!("blaze tree 3\nfile {hex} 0 {path}\n");
        assert!(matches!(
            tree::parse(bytes.as_bytes(), Global),
            Err(tree::TreeRefused::Line { line: 2, .. })
        ));
    }
}

#[test]
fn listing_shares_deep_directories_and_reports_both_sides_of_file_conflicts() {
    let file = |path| Entry { path, kind: Kind::File, blake3: Blake3::of(b""), len: 0 };
    let prefix = "ß/".repeat(1024);
    let mut entries = [
        file(alloc::format!("{prefix}a/name")),
        file(alloc::format!("{prefix}b/name")),
        file(alloc::format!("{prefix}a/other")),
    ];
    let bytes = tree::listing(&mut entries).unwrap();
    let parsed = tree::parse(&bytes, Global).unwrap();
    assert_eq!(parsed.len(), entries.len());
    for (row, entry) in parsed.iter().zip(&entries) {
        assert_eq!(
            (row.path, row.kind, row.blake3, row.len),
            (entry.path.as_str(), entry.kind, entry.blake3, entry.len)
        );
    }

    for (path, under) in [("x/SS", "x/ß/y"), ("x/ß", "x/SS/y")] {
        assert_eq!(
            tree::listing(&mut [file(path.into()), file(under.into())]),
            Err(tree::TreeRefused::Under { path: path.into(), under: under.into() })
        );
    }
}

#[test]
fn previous_magic_is_refused() {
    let alloc = Global;
    let mut b = crate::pack::Builder::new(
        crate::pack::Kind::Tree,
        [0u8; 32],
        crate::pack::Limits { most_files: 16, most_bytes: 1 << 20, most_path: 256 },
        64,
    )
    .expect("builder");
    b.file("src/lib.rs", crate::Mode::File, b"pub fn hi() {}\n").expect("add file");
    let mut record = b.finish().expect("finish");
    assert_eq!(&record.as_slice()[..8], crate::pack::MAGIC);
    // Rewriting header magic to previous BLZFPK06 (with valid BLAKE3 footer) must be refused.
    record.as_mut_slice()[..8].copy_from_slice(b"BLZFPK06");
    let body_len = record.len() - crate::pack::FOOTER;
    let new_digest = Blake3::of(&record.as_slice()[..body_len]).0;
    record.as_mut_slice()[body_len..].copy_from_slice(&new_digest);
    assert!(matches!(
        crate::PackView::open(record.as_slice()),
        Err(crate::PackRefused::Form { .. })
    ));
    assert!(matches!(
        crate::PackView::open_verified(record.as_slice()),
        Err(crate::PackRefused::Form { .. })
    ));
}

#[test]
fn blzfpk04_compresses_small_and_large_rust_files_and_round_trips() {
    let alloc = Global;
    let small_rs = concat!(
        "// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or\n",
        "// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license\n",
        "#![no_std]\nuse core::fmt::{self, Debug, Display};\n",
        "#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]\n",
        "pub struct Point { pub x: i32, pub y: i32 }\n",
        "impl fmt::Display for Point {\n",
        "    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, \"{},{}\", self.x, self.y) }\n",
        "}\n",
    );
    let mut large_rs = test_vec::<u8>();
    for i in 0..900u32 {
        let line = format!("pub const fn f_{i}(x: u64) -> u64 {{ x.wrapping_add({i}) }}\n");
        large_rs.extend_from_slice(line.as_bytes());
    }
    let tiny = b"tiny\n";

    let mut b = crate::pack::Builder::new(
        crate::pack::Kind::Tree,
        [7u8; 32],
        crate::pack::Limits { most_files: 16, most_bytes: 4 << 20, most_path: 256 },
        u64::try_from(small_rs.len() + large_rs.len() + tiny.len()).expect("source length"),
    )
    .expect("builder");
    b.file("src/small.rs", crate::Mode::File, small_rs.as_bytes()).expect("small");
    b.file("src/large.rs", crate::Mode::File, large_rs.as_slice()).expect("large");
    b.file("src/tiny.txt", crate::Mode::File, tiny).expect("tiny");
    let record = b.finish().expect("finish");

    let view = crate::PackView::open(record.as_slice()).expect("open");
    assert_eq!(view.len(), 3);
    assert_eq!(
        view.find_entry("src/small.rs").expect("small entry").codec,
        crate::Codec::ZstdRustDict
    );
    assert_eq!(view.find_entry("src/large.rs").expect("large entry").codec, crate::Codec::Zstd);
    assert_eq!(view.find_entry("src/tiny.txt").expect("tiny entry").codec, crate::Codec::Raw);
    assert!(
        view.data_len() < view.raw_data_len() / 3,
        "expected >3x compression: stored={} raw={}",
        view.data_len(),
        view.raw_data_len()
    );

    assert_eq!(
        view.read("src/small.rs").expect("read small").expect("some").bytes.as_slice(),
        small_rs.as_bytes()
    );
    assert_eq!(
        view.read("src/large.rs").expect("read large").expect("some").bytes.as_slice(),
        large_rs.as_slice()
    );
    assert_eq!(view.read("src/tiny.txt").expect("read tiny").expect("some").bytes.as_slice(), tiny);
}

#[test]
fn submodule_entries_commit_to_tree_digest_and_fail_closed_on_reads() {
    let alloc = Global;
    let limits = crate::pack::Limits { most_files: 16, most_bytes: 1 << 20, most_path: 256 };
    let oid_a = [0x11u8; 20];
    let oid_b = [0x22u8; 20];

    let build = |oid: [u8; 20]| {
        let mut b = crate::pack::Builder::new(crate::pack::Kind::Git, [9u8; 32], limits, 128)
            .expect("builder");
        b.file("Cargo.toml", crate::Mode::File, b"[package]\nname = \"v8\"\n").expect("manifest");
        b.file("src/lib.rs", crate::Mode::File, b"pub fn ok() {}\n").expect("lib");
        b.file("v8", crate::Mode::Submodule, &oid).expect("submodule");
        b.file("third_party/icu", crate::Mode::Submodule, &oid).expect("nested submodule");
        b.finish().expect("finish")
    };

    let rec_a = build(oid_a);
    let rec_b = build(oid_b);
    let view_a = crate::PackView::open(rec_a.as_slice()).expect("open a");
    let view_b = crate::PackView::open(rec_b.as_slice()).expect("open b");
    assert_ne!(
        view_a.tree(),
        view_b.tree(),
        "changing a submodule commit OID must change the tree listing digest"
    );

    // Normal files still read cleanly; prefix-similar non-submodule paths return Ok(None).
    assert_eq!(
        view_a.read("src/lib.rs").expect("read lib").expect("some").bytes.as_slice(),
        b"pub fn ok() {}\n"
    );
    assert!(view_a.read("v8_extra/foo.rs").expect("not under v8").is_none());
    assert!(view_a.read("missing.rs").expect("missing").is_none());

    // Metadata lookup exposes the submodule's pinned commit OID cleanly.
    let sub_entry = view_a.find_entry("v8").expect("v8 entry");
    assert_eq!(sub_entry.mode, crate::Mode::Submodule);
    assert_eq!(sub_entry.codec, crate::Codec::Raw);
    assert_eq!(sub_entry.submodule_commit(), Some(oid_a));

    // Reads at or beneath a recorded submodule fail closed naming path, submodule, and commit OID.
    for (bad_path, want_sub) in
        [("v8", "v8"), ("v8/src/lib.rs", "v8"), ("third_party/icu/Cargo.toml", "third_party/icu")]
    {
        let err = view_a.read(bad_path).expect_err("must fail closed");
        assert_eq!(
            err,
            crate::PackRefused::Submodule {
                path: crate::unpack::Cut::of(bad_path.as_bytes()),
                submodule: crate::unpack::Cut::of(want_sub.as_bytes()),
                commit: oid_a,
            }
        );
    }
    let idx = view_a.find_index("v8").expect("v8 index");
    assert!(matches!(view_a.read_at(idx), Err(crate::PackRefused::Submodule { .. })));

    // Submodule payload that is not 20 bytes is refused.
    let mut bad =
        crate::pack::Builder::new(crate::pack::Kind::Git, [9u8; 32], limits, 64).expect("builder");
    bad.file("v8", crate::Mode::Submodule, b"short").expect("begin");
    assert!(matches!(bad.finish(), Err(crate::PackRefused::Form { .. })));

    // Tree listing and parse reject non-20-byte submodule entries.
    let mut bad_entries = [crate::tree::Entry {
        path: alloc::string::String::from("v8"),
        kind: crate::tree::Kind::Submodule,
        blake3: crate::Blake3::of(&oid_a),
        len: 1,
    }];
    assert!(matches!(
        crate::tree::listing(&mut bad_entries),
        Err(crate::tree::TreeRefused::Path { .. })
    ));
    let bad_listing =
        alloc::format!("blaze tree 3\nsubmodule {} 1 v8\n", crate::Blake3::of(&oid_a).hex());
    assert!(matches!(
        crate::tree::parse(bad_listing.as_bytes(), Global),
        Err(crate::tree::TreeRefused::Line { line: 2, .. })
    ));
}

pub(crate) type TestVec<T> = alloc::vec::Vec<T>;

pub(crate) fn test_vec<T>() -> TestVec<T> {
    alloc::vec::Vec::new()
}

pub(crate) fn test_bytes(src: &[u8]) -> TestVec<u8> {
    let mut bytes = test_vec();
    bytes.extend_from_slice(src);
    bytes
}
