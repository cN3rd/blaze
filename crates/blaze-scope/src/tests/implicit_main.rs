#[test]
fn bare_using_distinguishes_callback_and_entry_return_arrows() {
    use crate::task::SplitTop;

    assert!(
        SplitTop::using_parameters("() using callback: fn() -> (), out: Out")
            .is_some_and(|names| names.eq(["callback", "out"]))
    );
    assert!(
        SplitTop::using_parameters("() using callback: fn() -> output!{}, out: Out")
            .is_some_and(|names| names.eq(["callback", "out"]))
    );
    assert!(
        SplitTop::using_parameters("() using out: Out -> ()")
            .is_some_and(|names| names.eq(["out"]))
    );
}
#[test]
fn capability_clause_starts_after_a_complete_return_type_and_before_contracts() {
    use crate::task::SplitTop;

    for signature in [
        "() -> using",
        "() -> module:: /* gap */ using",
        "() -> & /* gap */ 'a using",
        "() -> () requires using()",
        "() -> Result<(), E> effects {Panic} using (out: Out)",
        "() where T: using()",
        "() where u8: Copy requires using()",
        "() where u8: Copy ensures using()",
        "() where u8: 'static ensures using()",
    ] {
        assert!(SplitTop::using_parameters(signature).is_none(), "{signature}");
    }
    for signature in [
        "() -> () where u8: Copy using (out: Out)",
        "() where u8: Copy, requires<T>: Clone using (out: Out)",
        "() where u8: Copy, ensures /* gap */ : Clone using (out: Out)",
        "() using (out: Out) -> ()",
        "() -> output!() using (out: Out)",
        "() / {panic} using (out: Out)",
        "() / E using (out: Out)",
        "() -> Result<(), E> / {panic} using (out: Out)",
        "() where T: Copy / E using (out: Out)",
        "() ! E using (out: Out)",
        "() -> Result<(), E> ! E using (out: Out)",
        "() where T: Copy ! E using (out: Out)",
        "() ! {Panic} using (out: Out)",
        "() ! {} using (out: Out)",
        "() -> () ! {IO | Panic} using (out: Out)",
    ] {
        assert!(
            SplitTop::using_parameters(signature).is_some_and(|names| names.eq(["out"])),
            "{signature}"
        );
    }
    assert!(
        SplitTop::using_parameters("() using where T: Copy")
            .is_some_and(|mut names| names.next().is_none())
    );
    assert!(
        SplitTop::using_parameters("<T: Fn()>(f: T) -> Result<(), E> using (out) ensures using()")
            .is_some_and(|names| names.eq(["out"]))
    );
}
