use parser::Edition;

use crate::{Extensions, SourceFile};

#[test]
fn uniq_remains_an_identifier_in_rust() {
    for source in [
        "fn f(uniq: u32) { let uniq = 1; let _ = &uniq; let ref uniq = 2; }",
        "fn f(r: &uniq u32) {}",
        "#![blaze::uniq]\nfn f(r: &uniq u32) {}",
        "fn f() { let _ = &uniq x; }",
        "fn f(&uniq self) {}",
        "fn f() { let ref uniq x = 1; }",
        "fn f() { let &uniq x = r; }",
    ] {
        let parse = SourceFile::parse_shared_with(source, Edition::CURRENT, Extensions::NONE);
        let default = SourceFile::parse(source, Edition::CURRENT);
        assert_eq!(parse.debug_dump(), default.debug_dump(), "{source}");
        assert_eq!(parse.errors().is_empty(), source.contains("let uniq = 1"), "{source}");
    }
}
