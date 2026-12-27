use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use blaze_mem::{Frame, Tag};
use tempfile::TempDir;

use super::{member_hex, read_row};
use crate::sweep::{Follow, FromMeta, Leaves, Plant, Rows};

const LIB: &str = "mac/src/lib.rs";
const FILES: [(&str, &[u8]); 8] = [
    ("mac/Cargo.toml", b"[package]\nname = \"mac\"\n[lib]\nproc-macro = true\n"),
    (
        LIB,
        b"mod expand;\n#[proc_macro]\npub fn same(input: TokenStream) -> TokenStream { input }\n",
    ),
    ("mac/src/expand/mod.rs", b"pub fn nothing() {}\n"),
    ("mac/target/debug/junk", b"ignored target directory"),
    ("mac/.git/HEAD", b"ignored version control"),
    ("mac/.data/table.txt", b"walked dot directory"),
    ("mac/src/target/mod.rs", b"walked nested target directory"),
    ("app/src/main.rs", b"fn main() {}\n"),
];

fn oracle(content: &BTreeMap<String, Vec<u8>>) -> String {
    let mut files = content
        .iter()
        .filter_map(|(path, bytes)| {
            let rel = path.strip_prefix("mac/")?;
            let parts = rel.split('/').collect::<Vec<_>>();
            if (parts.len() > 1 && parts[0] == "target")
                || parts[..parts.len() - 1].contains(&".git")
            {
                return None;
            }
            Some((rel.to_owned(), bytes.clone()))
        })
        .collect::<Vec<_>>();
    blaze_proc_macro::module::files_digest(&mut files)
}

#[derive(Clone, Copy)]
enum Step {
    Nothing,
    Edit,
    Touch,
    Add,
}

fn check(step: Step) {
    let checkout = TempDir::new().expect("checkout");
    let root = checkout.path();
    let frame = Frame::new(Tag::Other).expect("frame");
    let mut content = BTreeMap::new();
    for (path, bytes) in FILES {
        write(root, path, bytes);
        content.insert(path.to_owned(), bytes.to_vec());
    }
    let mut first = Rows::new_in(&frame);
    read_row(root, &FromMeta::now(), "mac", &mut first, &frame).expect("crate rows");
    let before = member_hex(&first, "mac").expect("crate digest");
    assert_eq!(before, oracle(&content));
    let table = Leaves::bytes_in(&first, &frame).expect("leaf table").to_vec();

    match step {
        Step::Nothing => {}
        Step::Edit => {
            let mut bytes = content[LIB].clone();
            bytes.push(b'\n');
            write(root, LIB, &bytes);
            content.insert(LIB.to_owned(), bytes);
        }
        Step::Touch => {
            let file = fs::File::options().write(true).open(root.join(LIB)).expect("file");
            file.set_modified(SystemTime::now() + Duration::from_secs(3)).expect("touch");
        }
        Step::Add => {
            let path = "mac/src/expand/more.rs";
            let bytes = b"pub fn more() {}\n";
            write(root, path, bytes);
            content.insert(path.to_owned(), bytes.to_vec());
        }
    }

    let (last, older) = Leaves::of(&table).expect("table");
    assert!(older.is_none());
    let followed = Follow { stamps: FromMeta::now(), plant: Plant::None }
        .follow(root, None, &last, &frame)
        .expect("follow");
    let after = if followed.layout_moved {
        let mut laid = Rows::new_in(&frame);
        read_row(root, &FromMeta::now(), "mac", &mut laid, &frame).expect("new rows");
        member_hex(&laid, "mac").expect("new digest")
    } else {
        member_hex(&followed.now, "mac").expect("standing digest")
    };
    assert_eq!(after, oracle(&content));
    assert_eq!(followed.layout_moved, matches!(step, Step::Edit | Step::Add));
    assert_eq!(before == after, matches!(step, Step::Nothing | Step::Touch));
}

fn write(root: &Path, path: &str, bytes: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, bytes).expect("write");
}

#[test]
fn an_unchanged_member_macro_crate_is_read_no_byte() {
    check(Step::Nothing);
}

#[test]
fn an_edit_of_a_member_macro_file_gives_a_new_digest() {
    check(Step::Edit);
}

#[test]
fn a_touched_member_macro_file_is_read_once_and_the_digest_stands() {
    check(Step::Touch);
}

#[test]
fn a_file_added_to_a_member_macro_crate_gives_a_new_digest() {
    check(Step::Add);
}
