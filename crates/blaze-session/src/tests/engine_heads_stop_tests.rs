use super::engine_check_tests::{TestWorld, boxed, opts, write_world as write};
use crate::engine_status::{Asking, Plant};
use blaze_core::run_signals::By;
use blaze_engine::Stage;

#[test]
fn a_status_asked_in_heads_counts_the_head_tasks() {
    let io = TestWorld::new();
    write(
        &io,
        "Cargo.toml",
        "[package]\nname = \"status_heads\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(&io, "src/lib.rs", "pub fn one() -> u8 { 1 }\npub fn two() -> u8 { one() }\n");
    let mut options = opts(&io, 2, true);
    options.status = Asking {
        requests: None,
        every: None,
        plant: Plant::StatusAfter { stage: Stage::Heads, done: 1, by: By::User1 },
    };
    let mut phases = boxed(crate::phases::Phases::new);
    let render_storage = crate::print::RenderStorage::default();
    let mut shown = crate::print::Shown::new(
        blaze_report::frame::Caps::LINES,
        blaze_report::frame::plain::View::Person,
        "/ws",
        &render_storage,
    );
    let (mut out, mut err) = (std::vec::Vec::new(), std::vec::Vec::new());
    let checked =
        crate::engine_check::check(io.root(), options, &mut shown, &mut phases, &mut out, &mut err)
            .expect("check");
    let stderr = String::from_utf8(err).expect("status is text");
    assert!(checked.stages[Stage::Heads.index()].entered > 0);
    assert_eq!(stderr.matches("(asked by SIGUSR1)").count(), 1, "{stderr}");
    let (done, started, known) = super::engine_status_tests::counts(&stderr, Stage::Heads);
    assert!(known >= started && started >= done && done > 0, "{stderr}");
}
