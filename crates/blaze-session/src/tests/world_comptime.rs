use blaze_comptime_sys::comptime::{Difference, Outcome, first_difference};

const EXPECTED: &str = include_str!("../../../blaze-cli/tests/fixtures/derive-hello/expected.rs");

fn rendered(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn stated(tokens: &[u8]) -> Outcome<'_> {
    Outcome { tokens, diagnostics: &[], reads: &[], facts: &[] }
}

#[test]
fn the_rungs_comparison_finds_a_changed_byte() {
    let want = rendered(EXPECTED);
    assert_eq!(want, "impl Greeter { pub const HELLO: &'static str = \"Greeter\"; }");
    assert_eq!(first_difference(&stated(want.as_bytes()), &stated(want.as_bytes())), None);
    let changed = want.replace("\"Greeter\"", "\"Greetes\"");
    let at = want.find("\"Greeter\"").expect("the literal") + 7;
    assert_eq!(
        first_difference(&stated(want.as_bytes()), &stated(changed.as_bytes())),
        Some(Difference::Tokens { at, wasm: Some(b'r'), native: Some(b's') })
    );
}
