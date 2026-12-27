//! A git dependency's tar as `git archive` writes it: a pax global header first (the commit
//! id), then the tree. The header is metadata and is skipped; the files are kept.

use crate::Oid;
use crate::unpack::{Limits, git_record_in};
use alloc::alloc::Global;

fn entry(out: &mut tar::Builder<Vec<u8>>, path: &str, kind: tar::EntryType, bytes: &[u8]) {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(kind);
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_path(path).expect("a path");
    header.set_cksum();
    out.append(&header, bytes).expect("an entry");
}

#[test]
fn a_git_archive_with_a_pax_global_header_unpacks() {
    let mut tar = tar::Builder::new(Vec::new());
    entry(
        &mut tar,
        "pax_global_header",
        tar::EntryType::XGlobalHeader,
        b"52 comment=8f392032fadf15b5e6b9b7b6add21875575d67af\n",
    );
    entry(&mut tar, "Cargo.toml", tar::EntryType::Regular, b"[package]\nname = \"itoa\"\n");
    entry(&mut tar, "src/lib.rs", tar::EntryType::Regular, b"pub fn f() {}\n");
    let bytes = tar.into_inner().expect("a tar");
    let alloc = Global;
    let made = git_record_in(Oid([0x8f; 20]), &bytes, &Limits::REAL, std::vec::Vec::new(), alloc);
    assert!(made.is_ok(), "{:?}", made.err());
}
