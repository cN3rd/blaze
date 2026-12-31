//! Compare scalar and vector searches on drawn texts and crates.
use alloc::string::String;
use core::{fmt, marker::PhantomData};

use blaze_sim::{Broken, Config, Tape, check};

use super::{
    FeatureCfg, FeatureSources, Jump, Lex, LibFeatures, Listed, Scalar, ScanError, Vector,
};

/// The bytes that start, end or escape a comment, a string, a char or a lifetime, and the
/// forms they make together; between them a drawn run of filler, so a search crosses a
/// long stretch (blaze-memchr's vector loop runs on 16 bytes and more) as well as a short.
const MARKS: &[&str] = &[
    "/", "*", "\"", "\\", "'", "#", "r", "b", "c", "\n", " ", "{", "}", "é", "//", "/*", "*/",
    "r#\"", "\"#", "br\"", "b'", "'a", "'\\''", "\\\"",
];

/// A text of drawn marks and filler runs, up to about 2,500 bytes.
fn drawn_text(tape: &Tape) -> String {
    let mut text = String::new();
    let pieces = tape.int_in(0..=24usize, "pieces");
    for _ in 0..pieces {
        if tape.weighted(&[1, 2], "filler or mark") == 0 {
            let run = tape.int_in(0..=100usize, "filler bytes");
            for _ in 0..run {
                text.push('x');
            }
        } else {
            text.push_str(tape.one_of(MARKS, "mark"));
        }
    }
    text
}

#[derive(Debug)]
enum LexBroken {
    /// The two lexings part at step `step` (or one ends there).
    Parts { step: usize, len: usize },
}

impl fmt::Display for LexBroken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LexBroken::Parts { step, len } => {
                write!(f, "a {len}-byte text lexes otherwise by the vector search at step {step}")
            }
        }
    }
}

fn compare<J: Jump>(text: &str) -> Result<(), Broken<LexBroken>> {
    let mut want = Lex::<Scalar> { text, at: 0, jump: PhantomData };
    let mut got = Lex::<J> { text, at: 0, jump: PhantomData };
    // Each token consumes at least one byte, followed by one end or error step.
    for step in 0..=text.len() {
        let expected = want.next();
        if expected != got.next() {
            return Err(Broken::Oracle(LexBroken::Parts { step, len: text.len() }));
        }
        if !matches!(expected, Ok(Some(_))) {
            return Ok(());
        }
    }
    Err(Broken::Oracle(LexBroken::Parts { step: text.len(), len: text.len() }))
}

/// Every step of a drawn text lexes the same by the vector search as byte by byte (tokens,
/// their bytes, the end, the byte of an error).
#[test]
fn vector_lexes_as_scalar() {
    check(Config::cases(1024), |tape| compare::<Vector>(&drawn_text(tape)));
}

/// Items with stability attributes in places that declare, mention or hide them, each with
/// the bytes that start comments and strings around it, and two that do not close.
const ITEMS: &[&str] = &[
    "#[stable(feature = \"a\", since = \"1\")]\npub fn a() {}\n",
    "#[unstable(feature = \"b\", issue = \"none\")]\npub struct B {\n    #[stable(feature = \"field\", since = \"1\")]\n    pub f: u8,\n}\n",
    "/// a doc with #[unstable(feature = \"in_doc\")] and a \" and a '\n",
    "/* a block /* nested */ #[stable(feature = \"in_block\")] */\n",
    "// a line #[stable(feature = \"in_line\")]\n",
    "const S: &str = \"an escape \\\" #[stable(feature = \\\"in_string\\\")]\";\n",
    "const R: &str = r#\"raw \" #[unstable(feature = \"in_raw\")]\"#;\n",
    "const C: char = '\\'';\nconst D: u8 = b'\"';\n",
    "fn l<'a>(x: &'a u8) -> u8 { *x }\n",
    "macro_rules! m { () => { #[unstable(feature = \"mentioned\")] fn y() {} }; }\n",
    "mod inner {\n    #[stable(feature = \"inner\", since = \"1\")]\n    pub fn i() {}\n}\n",
    "impl S {\n    #[rustc_const_unstable(feature = \"const_s\", issue = \"none\")]\n    pub const fn s() {}\n}\n",
    "\"an unclosed string\n",
    "/* an unclosed comment\n",
];

/// One file, the crate's root.
struct One<'t>(&'t str);

const ROOT: &str = "/0/c/src/lib.rs";

impl<'t> FeatureSources<'t> for One<'t> {
    fn read(&self, path: &str) -> Option<&'t str> {
        (path == ROOT).then_some(self.0)
    }
}

impl FeatureCfg for One<'_> {
    fn eval(&self, predicate: &str) -> Option<bool> {
        (predicate == "on").then_some(true)
    }
}

fn scan_one<'t, J: Jump>(text: &'t str) -> Result<Listed<'t>, ScanError> {
    let input = One(text);
    let mut features = LibFeatures::new();
    features.scan_with::<J, _, _>(&input, ROOT, &input)?;
    Ok(features.listed())
}

#[test]
fn nested_cfg_attr_resumes_siblings_and_obeys_the_limit() {
    for depth in [super::MOST_DEPTH, super::MOST_DEPTH + 1] {
        let mut source = String::from("#[");
        for _ in 0..depth {
            source.push_str("cfg_attr(on,");
        }
        source.push_str(r#"stable(feature="inner")"#);
        for _ in 1..depth {
            source.push(')');
        }
        source.push_str(r#",stable(feature="outer"))] fn f() {}"#);
        let result = scan_one::<Vector>(&source);
        if depth == super::MOST_DEPTH {
            assert_eq!(result.expect("at limit").declared.as_slice(), &["inner", "outer"]);
        } else {
            assert!(matches!(result, Err(ScanError::TooDeep { .. })));
        }
    }
}

#[test]
fn recursive_items_stop_on_cycles_and_deep_inline_modules() {
    for source in [r#"include!("lib.rs");"#, r#"#[path="lib.rs"] mod cycle;"#] {
        assert!(matches!(scan_one::<Scalar>(source), Err(ScanError::TooDeep { .. })));
    }
    let mut source = String::new();
    for _ in 0..=super::MOST_ITEM_DEPTH {
        source.push_str("mod m {");
    }
    for _ in 0..=super::MOST_ITEM_DEPTH {
        source.push('}');
    }
    assert!(matches!(scan_one::<Scalar>(&source), Err(ScanError::TooDeep { .. })));
}

#[test]
fn invalid_search_offsets_are_lexical_errors() {
    #[derive(Clone, Copy)]
    struct Invalid;
    impl Jump for Invalid {
        fn byte(_: u8, _: &[u8]) -> Option<usize> {
            Some(usize::MAX)
        }
        fn either(_: u8, _: u8, _: &[u8]) -> Option<usize> {
            Some(1)
        }
    }
    for text in ["//comment", "/*comment*/", "\"é\"", "r\"raw\"", "'\\n'"] {
        assert!(matches!(scan_one::<Invalid>(text), Err(ScanError::Text { .. })));
    }
}

/// A drawn crate of those items, with doc comments of drawn length between them, lists the
/// same features (or is refused at the same byte for the same reason) by both searches.
#[test]
fn vector_scans_as_scalar() {
    check(Config::cases(512), |tape: &Tape| {
        let mut text = String::new();
        let items = tape.int_in(0..=12usize, "items");
        for _ in 0..items {
            let doc = tape.int_in(0..=200usize, "doc bytes");
            if doc > 0 {
                text.push_str("/// ");
                for _ in 0..doc {
                    text.push('x');
                }
                text.push('\n');
            }
            text.push_str(tape.one_of(ITEMS, "item"));
        }
        let want = scan_one::<Scalar>(text.as_str());
        let got = scan_one::<Vector>(text.as_str());
        assert_eq!(got, want, "the crate:\n{}", text.as_str());
    });
}

#[test]
fn nested_stability_arguments_obey_the_group_limit() {
    let mut text = String::from("#[stable(feature = \"ok\", nested(");
    for _ in 0..=super::MOST_DEPTH {
        text.push('(');
    }
    for _ in 0..=super::MOST_DEPTH {
        text.push(')');
    }
    text.push_str("))] struct S;");
    assert!(matches!(scan_one::<Scalar>(&text), Err(ScanError::TooDeep { .. })));
}
