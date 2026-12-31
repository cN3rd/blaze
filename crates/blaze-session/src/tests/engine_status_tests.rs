//! Sans-IO status board and watcher behavior.

use core::fmt::Write as _;

use crate::engine_status::{
    Act, Asking, Board, Claim, Heading, Label, Plant, STOP_BOUND, Watch, write_status,
};
use arrayvec::ArrayString;
use blaze_core::run_signals::{By, Requests};
use blaze_engine::Stage;

const SEC: u64 = 1_000_000_000;

#[test]
fn a_status_asked_mid_run_changes_nothing() {
    use super::engine_check_tests::{TestWorld, boxed, engine_opts, opts, write_world as write};

    let fixture = || {
        let io = TestWorld::new();
        write(
            &io,
            "Cargo.toml",
            "[package]\nname = \"status_test\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write(
            &io,
            "src/lib.rs",
            "pub fn one() -> u8 { 1 }\npub fn two() -> u8 { one() }\npub fn three() -> u8 { two() }\n",
        );
        io
    };
    let quiet_world = fixture();
    let (_, quiet) = engine_opts(&quiet_world, opts(&quiet_world, 2, true));
    let asked_world = fixture();
    let mut options = opts(&asked_world, 2, true);
    options.status = Asking {
        requests: None,
        every: None,
        plant: Plant::StatusAfter { stage: Stage::Bodies, done: 1, by: By::User1 },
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
    let asked = crate::engine_check::check(
        asked_world.root(),
        options,
        &mut shown,
        &mut phases,
        &mut out,
        &mut err,
    )
    .expect("status request");
    let stderr = std::string::String::from_utf8(err).expect("status is text");
    assert_eq!(stderr.matches("(asked by SIGUSR1)").count(), 1, "{stderr}");
    assert_eq!(asked.status, quiet.status, "status request does not change exit status");
    assert_eq!((asked.tasks, asked.entered, asked.puts), (quiet.tasks, quiet.entered, quiet.puts));
    assert_eq!(asked.records.digest(), quiet.records.digest(), "every record must be identical");
    assert_eq!(asked.bodies, quiet.bodies, "the body verdicts must be identical");
}

/// A stage's row's counts (done, started, known), from `stage X: tasks D done / S started / K known`.
pub(super) fn counts(text: &str, stage: Stage) -> (u64, u64, u64) {
    let mut head = ArrayString::<32>::new();
    write!(head, "stage {stage:?}").expect("a short name");
    let row = text
        .lines()
        .find(|line| {
            line.strip_prefix(head.as_str())
                .is_some_and(|rest| rest.starts_with(':') || rest.starts_with(" (running):"))
        })
        .unwrap_or_else(|| panic!("no row of {stage:?} in\n{text}"));
    let mut numbers = row
        .split_once("tasks ")
        .expect("its tasks")
        .1
        .split(' ')
        .filter_map(|word| word.parse::<u64>().ok());
    let mut next = || numbers.next().unwrap_or_else(|| panic!("three counts in `{row}`"));
    (next(), next(), next())
}

/// (c) A worker that never reaches a scheduling point: the stop asked at 1 s, nothing before
/// the bound, the watcher's stop at 3.0 s (1 s + [`STOP_BOUND`]), its text naming the task,
/// "did not stop: `x::y` (running 3.0 s)". CONTROL: a driver that claims the stop first leaves
/// the watcher nothing to do; the task ended, nothing is named.
#[test]
fn a_stuck_worker_is_named_by_the_watcher_within_the_bound() {
    assert_eq!(STOP_BOUND.as_secs(), 2);
    let requests = Requests::new();
    let asking = Asking { requests: Some(&requests), every: None, plant: Plant::None };
    let board = Board::new(&asking, core::time::Duration::ZERO);
    let mark = board.phase_began(Stage::Bodies, 3, 0);
    let stuck = board.show(Stage::Bodies, Label::of("x::y"), 4096, 0);
    let mut watch = Watch::new(None);
    assert_eq!(
        watch.look(SEC / 2, board.stopping(), board.take_status(), false),
        Act::Nothing,
        "nothing asked"
    );
    requests.ask_stop(By::Terminate);
    requests.ask_stop(By::Interrupt);
    assert_eq!(
        watch.look(SEC, board.stopping(), board.take_status(), false),
        Act::Nothing,
        "the stop asked: the workers' turn"
    );
    assert_eq!(
        watch.look(3 * SEC - 1, board.stopping(), board.take_status(), false),
        Act::Nothing,
        "within the bound"
    );
    assert_eq!(
        watch.look(3 * SEC, board.stopping(), board.take_status(), false),
        Act::Stopped(By::Terminate),
        "the bound passed; the first stop kept"
    );
    assert_eq!(
        watch.look(4 * SEC, board.stopping(), board.take_status(), false),
        Act::Nothing,
        "the stop is written once"
    );
    assert!(board.claim(Claim::Watcher), "the watcher writes it");
    assert!(!board.claim(Claim::Driver), "a late driver writes nothing");
    let mut text = ArrayString::<{ 32 << 10 }>::new();
    write_status(&board, Heading::Stopped { by: By::Terminate, stuck: true }, 3 * SEC, &mut text)
        .expect("it fits");
    let text = text.as_str();
    assert!(text.starts_with("stopped at 3.0 s by SIGTERM in stage Bodies\n"), "{text}");
    assert!(
        text.contains("did not stop: `x::y` (running 3.0 s)\n"),
        "the stuck task named:\n{text}"
    );
    assert!(text.contains("stage Bodies (running): tasks 0 done / 1 started / 3 known"), "{text}");
    // CONTROL: the driver claimed the stop before the bound.
    let mut early = Watch::new(None);
    assert_eq!(early.look(SEC, Some(By::Terminate), None, false), Act::Nothing);
    assert_eq!(
        early.look(3 * SEC, Some(By::Terminate), None, true),
        Act::Nothing,
        "claimed by the driver"
    );
    stuck.end(3 * SEC);
    board.phase_ended(mark, 3, 3 * SEC);
    let mut after = ArrayString::<{ 32 << 10 }>::new();
    write_status(&board, Heading::Stopped { by: By::Terminate, stuck: true }, 3 * SEC, &mut after)
        .expect("it fits");
    assert!(
        !after.as_str().contains("did not stop: `"),
        "CONTROL: the task ended, none named:\n{}",
        after.as_str()
    );
}

/// The periodic line is due once an interval, and a status asked is written before a line.
#[test]
fn the_line_is_due_once_an_interval() {
    let mut watch = Watch::new(Some(core::time::Duration::from_secs(30)));
    assert_eq!(watch.look(29 * SEC, None, None, false), Act::Nothing);
    assert_eq!(watch.look(30 * SEC, None, None, false), Act::Line);
    assert_eq!(watch.look(31 * SEC, None, None, false), Act::Nothing);
    assert_eq!(watch.look(61 * SEC, None, Some(By::Info), false), Act::Status(By::Info));
    assert_eq!(watch.look(61 * SEC, None, None, false), Act::Line);
    let board = Board::new(&Asking::NONE, core::time::Duration::ZERO);
    let _mark = board.phase_began(Stage::Bodies, 9120, 0);
    let _long = board.show(Stage::Bodies, Label::of("tempo_node::run"), 0, 79 * SEC);
    let mut line = ArrayString::<512>::new();
    crate::engine_status::line(&board, 120 * SEC, &mut line).expect("it fits");
    let line = line.as_str();
    assert!(line.starts_with("t 120 s · Bodies 0/9120 tasks · footprint "), "{line}");
    assert!(line.ends_with(" · longest: tempo_node::run 41 s\n"), "{line}");
}

/// The status board keeps build.rs, fetch, proc-macro, and Blaze work separate without changing
/// stage task counts for `show_activity`.
#[test]
fn board_separates_build_rs_fetch_proc_macro_and_blaze_in_periodic_output() {
    let board = Board::new(&Asking::NONE, core::time::Duration::ZERO);
    let _scripts_mark = board.phase_began(Stage::Scripts, 10, 0);
    let _names_mark = board.phase_began(Stage::Names, 100, 0);
    let _bodies_mark = board.phase_began(Stage::Bodies, 400, 0);

    // Start slower build.rs script AFTER a faster one to verify slowest-first sorting.
    let _fast_script = board.show_kind(
        Stage::Scripts,
        blaze_cli_core::status::WorkKind::BuildScript,
        Label::of("openssl-sys"),
        0,
        116_800_000_000,
    );
    let _slow_script = board.show_kind(
        Stage::Scripts,
        blaze_cli_core::status::WorkKind::BuildScript,
        Label::of("librocksdb-sys · cc/c++"),
        0,
        77_900_000_000,
    );
    let _fetch = board.show_kind(
        Stage::Units,
        blaze_cli_core::status::WorkKind::Fetch,
        Label::of("tokio"),
        0,
        118_200_000_000,
    );
    // Live proc-macro expansion via `show_activity` must appear without changing stage counts.
    let _proc = board.show_activity(
        blaze_cli_core::status::WorkKind::ProcMacro,
        Label::of("serde_derive"),
        117_600_000_000,
    );
    let _name_task = board.show(Stage::Names, Label::of("reth-db"), 0, 119_500_000_000);
    let _body_task = board.show(Stage::Bodies, Label::of("tempo-node"), 0, 119_200_000_000);

    let now_ns = 120 * SEC;

    // 1. Verify `--status-every` plain log line explicitly separates external work.
    let mut periodic = ArrayString::<1024>::new();
    crate::engine_status::line(&board, now_ns, &mut periodic).expect("periodic fits");
    let periodic = periodic.as_str();
    assert!(
        periodic.contains(" · build.rs [external]: librocksdb-sys · cc/c++ 42 s, openssl-sys 3 s"),
        "expected build.rs external attribution sorted slowest-first:\n{periodic}"
    );
    assert!(periodic.contains(" · fetch: tokio 1 s"), "expected fetch attribution:\n{periodic}");
    assert!(
        periodic.contains(" · proc-macro: serde_derive 2 s"),
        "expected proc-macro attribution:\n{periodic}"
    );
    assert!(periodic.ends_with(" · longest: librocksdb-sys · cc/c++ 42 s\n"), "{periodic}");

    // 3. Verify `show_activity` did not alter stage task counters.
    let mut dump = ArrayString::<{ 32 << 10 }>::new();
    write_status(&board, Heading::End, now_ns, &mut dump).expect("dump fits");
    assert_eq!(
        counts(dump.as_str(), Stage::Names),
        (0, 1, 100),
        "show_activity must not alter Names started count"
    );
    assert_eq!(
        counts(dump.as_str(), Stage::Bodies),
        (0, 1, 400),
        "show_activity must not alter Bodies started count"
    );
}

/// `DashboardSnapshot` emitted by `report_live` captures all 20 (18+) active workers without
/// truncating to `MAX_GROUP_ITEMS = 3`, all 7 engine phases (`Stage::ALL`) with exact counts and
/// states, cache hits, diagnostic error/warning counts, and the top-8 completed slowest items
/// (`>= 200 ms`, cold path only).
#[test]
fn dashboard_snapshot_captures_all_workers_seven_phases_and_slowest_items() {
    let board = Board::new(&Asking::NONE, core::time::Duration::ZERO);
    board.set_workers(24);
    board.record_errors(2);
    board.record_warnings(5);

    // 1. Units (Done, 12/12, 10 cached)
    let units_mark = board.phase_began(Stage::Units, 12, 0);
    board.record_cached(Stage::Units, 10);
    board.phase_ended(units_mark, 12, 100_000_000);

    // 2. Scripts (Active, 2/4 done, 1 cached, 2 active BuildScript workers)
    let _scripts_mark = board.phase_began(Stage::Scripts, 4, 100_000_000);
    board.record_cached(Stage::Scripts, 1);
    for i in 0..2u64 {
        let fast_script = board.show_kind(
            Stage::Scripts,
            blaze_cli_core::status::WorkKind::BuildScript,
            Label::of("fast-script"),
            0,
            100_000_000 + i * 20_000_000,
        );
        fast_script.end(150_000_000 + i * 20_000_000);
    }

    // 3. Outlines (Done, 80/80, 75 cached)
    let outlines_mark = board.phase_began(Stage::Outlines, 80, 200_000_000);
    board.record_cached(Stage::Outlines, 75);
    board.phase_ended(outlines_mark, 80, 350_000_000);

    // 4. Names (Done, 30/30)
    let names_mark = board.phase_began(Stage::Names, 30, 350_000_000);
    board.phase_ended(names_mark, 30, 600_000_000);

    // 5. Heads (Done, 200/200)
    let heads_mark = board.phase_began(Stage::Heads, 200, 600_000_000);
    board.phase_ended(heads_mark, 200, 800_000_000);

    // 6. Bodies (Active, 11/500 done + 16 active Blaze workers)
    let _bodies_mark = board.phase_began(Stage::Bodies, 500, 800_000_000);

    // Fast completed task (150 ms < SLOW_ITEM_MIN_NS = 200 ms): must NOT enter slowest ring.
    let fast_body = board.show(Stage::Bodies, Label::of("fast_crate::tiny_fn"), 0, 1_000_000_000);
    fast_body.end(1_150_000_000);

    // 10 slow completed tasks (>= 200 ms) out of order: top 8 must be retained descending.
    let slow_ms: [u64; 10] = [400, 2_500, 250, 900, 600, 1_500, 300, 800, 500, 700];
    for (idx, dur_ms) in slow_ms.into_iter().enumerate() {
        let mut label = Label::EMPTY;
        _ = write!(label, "slow_crate::fn_{idx:02}");
        let start_ns =
            2_000_000_000 + u64::try_from(idx).expect("fixture index fits u64") * 10_000_000;
        let run = board.show(Stage::Bodies, label, 0, start_ns);
        run.end(start_ns + dur_ms * 1_000_000);
    }

    // 7. Lints remains Pending (0/0).

    // Launch 20 simultaneous active workers (2 BuildScript + 1 Fetch + 1 ProcMacro + 16 Blaze).
    let now_ns = 20 * SEC;
    let _active_scripts = [
        board.show_kind(
            Stage::Scripts,
            blaze_cli_core::status::WorkKind::BuildScript,
            Label::of("openssl-sys"),
            0,
            16 * SEC,
        ),
        board.show_kind(
            Stage::Scripts,
            blaze_cli_core::status::WorkKind::BuildScript,
            Label::of("librocksdb-sys"),
            0,
            12 * SEC,
        ),
    ];
    let _active_fetch =
        board.show_activity(blaze_cli_core::status::WorkKind::Fetch, Label::of("tokio"), 17 * SEC);
    let _active_pm = board.show_activity(
        blaze_cli_core::status::WorkKind::ProcMacro,
        Label::of("serde_derive"),
        18 * SEC,
    );
    let _active_blaze: [crate::engine_status::Running<'_>; 16] = core::array::from_fn(|i| {
        let mut label = Label::EMPTY;
        _ = write!(label, "worker_crate_{i:02}::body_{i:02}");
        let start_ms = 19_000u64.saturating_sub(u64::try_from(i + 1).unwrap_or(0) * 100);
        board.show(Stage::Bodies, label, 0, start_ms * 1_000_000)
    });

    // Capture the emitted `Step::Workers` and `Step::Dashboard` via `report_live`.
    struct Capture {
        workers_step: parking_lot::Mutex<Option<u16>>,
        snapshot: parking_lot::Mutex<Option<blaze_cli_core::status::DashboardSnapshot>>,
    }
    impl blaze_cli_core::status::Watch for Capture {
        fn see(&self, step: blaze_cli_core::status::Step<'_>) {
            match step {
                blaze_cli_core::status::Step::Workers(w) => *self.workers_step.lock() = Some(w),
                blaze_cli_core::status::Step::Dashboard(snap) => {
                    *self.snapshot.lock() = Some(*snap)
                }
                blaze_cli_core::status::Step::Began(_)
                | blaze_cli_core::status::Step::Placed { .. }
                | blaze_cli_core::status::Step::Resolving { .. }
                | blaze_cli_core::status::Step::Answered(_)
                | blaze_cli_core::status::Step::Started
                | blaze_cli_core::status::Step::Waits
                | blaze_cli_core::status::Step::Answers
                | blaze_cli_core::status::Step::Progress { .. }
                | blaze_cli_core::status::Step::Activity(_)
                | blaze_cli_core::status::Step::Target(_)
                | blaze_cli_core::status::Step::ProgressCap(_)
                | blaze_cli_core::status::Step::Says => {}
            }
        }
        fn paths(&self) -> bool {
            true
        }
    }
    let capture = Capture {
        workers_step: parking_lot::Mutex::new(None),
        snapshot: parking_lot::Mutex::new(None),
    };
    crate::engine_status::report_live(&board, now_ns, &capture);

    assert_eq!(*capture.workers_step.lock(), Some(24));
    let snap = capture.snapshot.lock().expect("report_live must emit Step::Dashboard");

    // Verify all 20 active workers captured (never truncated at 3) in external-first, slowest-first order.
    assert_eq!(snap.total_workers, 24);
    assert_eq!(snap.active_workers, 20);
    assert_eq!(snap.workers().len(), 20, "must capture all 20 active workers");
    assert_eq!(snap.workers()[0].kind, blaze_cli_core::status::WorkKind::BuildScript);
    assert_eq!(snap.workers()[0].label.as_str(), "librocksdb-sys");
    assert_eq!(snap.workers()[0].elapsed_ms, 8_000);
    assert_eq!(snap.workers()[1].kind, blaze_cli_core::status::WorkKind::BuildScript);
    assert_eq!(snap.workers()[1].label.as_str(), "openssl-sys");
    assert_eq!(snap.workers()[1].elapsed_ms, 4_000);
    assert_eq!(snap.workers()[2].kind, blaze_cli_core::status::WorkKind::Fetch);
    assert_eq!(snap.workers()[2].label.as_str(), "tokio");
    assert_eq!(snap.workers()[3].kind, blaze_cli_core::status::WorkKind::ProcMacro);
    assert_eq!(snap.workers()[3].label.as_str(), "serde_derive");
    assert_eq!(snap.workers()[4].kind, blaze_cli_core::status::WorkKind::Blaze);
    assert_eq!(snap.workers()[4].label.as_str(), "worker_crate_15::body_15");
    assert_eq!(snap.workers()[4].elapsed_ms, 2_600);
    assert_eq!(snap.workers()[19].kind, blaze_cli_core::status::WorkKind::Blaze);
    assert_eq!(snap.workers()[19].label.as_str(), "worker_crate_00::body_00");
    assert_eq!(snap.workers()[19].elapsed_ms, 1_100);

    // Verify all 7 engine phases and their exact counts/states.
    let phases = snap.phases();
    assert_eq!(phases.len(), blaze_engine::STAGES);
    let expected_phases = [
        ("units", blaze_cli_core::status::PhaseState::Done, 12u32, 12u32),
        ("scripts", blaze_cli_core::status::PhaseState::Active, 2, 4),
        ("outlines", blaze_cli_core::status::PhaseState::Done, 80, 80),
        ("names", blaze_cli_core::status::PhaseState::Done, 30, 30),
        ("heads", blaze_cli_core::status::PhaseState::Done, 200, 200),
        ("bodies", blaze_cli_core::status::PhaseState::Active, 11, 500),
        ("lints", blaze_cli_core::status::PhaseState::Pending, 0, 0),
    ];
    for (got, (name, state, done, total)) in phases.iter().zip(expected_phases) {
        assert_eq!(got.name.as_str(), name);
        assert_eq!(got.state, state, "phase {name} state");
        assert_eq!((got.done, got.total), (done, total), "phase {name} counts");
    }

    // Verify aggregate progress, cache hits, progress cap, errors & warnings.
    assert_eq!((snap.done, snap.total), (335, 826));
    assert_eq!(snap.cached_count, 86);
    assert_eq!(snap.progress_cap, 90);
    assert_eq!(snap.errors, 2);
    assert_eq!(snap.warnings, 5);

    // Verify TOP_SLOWEST = 8 completed slow items (>= 200 ms) sorted descending, fast item excluded.
    let slowest = snap.slowest();
    assert_eq!(slowest.len(), blaze_cli_core::status::MAX_SLOWEST);
    let got_ms: [u64; 8] = core::array::from_fn(|i| slowest[i].elapsed_ms);
    assert_eq!(got_ms, [2_500, 1_500, 900, 800, 700, 600, 500, 400]);
    assert!(
        slowest.iter().all(|item| item.label.as_str() != "fast_crate::tiny_fn"),
        "fast < 200 ms item must not enter slowest ring"
    );

    // Verify per-worker-slot sliding-window busy tracking on `core_util` (20/24 active).
    assert_eq!(snap.core_util.worker_slot_count, 24);
    assert_eq!(snap.core_util.active_count(), 20);
    assert_eq!(snap.core_util.aggregate_pct(), 83);
}
