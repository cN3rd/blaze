//! A member build script's reads of the checkout, end to end through `engine-check` on a
//! real filesystem (engine_script_reads.rs). The script is a test double
//! (engine_scripts.rs `ScriptRunner`) in place of the job and the script run: it reads
//! `stat:pkg`, `dir:pkg/data` and `file:pkg/data/in.txt`, each answered as the sandbox answers
//! (`engine_script_reads::now`), and prints `cargo::rustc-cfg=pkg_flag`, always (`Fixed`) or only
//! while `in.txt` holds `one` (`ByBytes`). Its record is made by the one maker of a script's
//! record (scripts.rs `outputs_record`). `pkg`'s `f` exists under that cfg; `app`'s `g` calls it.

use super::engine_check;
use super::engine_check_tests::{TestWorld, stdout, write};

use core::sync::atomic::{AtomicU32, Ordering};

use crate::engine_script_reads::{self as reads, ReadKind};
use crate::sweep::{Plant, Stamp, Stamps};

use super::engine_check_tests::engine_from;

/// No stamp proves anything (the double reads every answer, as the sandbox does).
struct NoStamps;

impl Stamps for NoStamps {
    fn stamp(&self, _: &str, _: &crate::sweep::Stat) -> Option<Stamp> {
        None
    }

    fn swept_at_ns(&self) -> u64 {
        0
    }

    fn granularity_ns(&self) -> u64 {
        1
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Prints {
    /// `pkg_flag` whatever `in.txt` holds: an edit of it changes no output.
    Fixed,
    /// `pkg_flag` only while `in.txt` holds `one\n`.
    ByBytes,
}

const READS: [(ReadKind, &str); 3] =
    [(ReadKind::Stat, "pkg"), (ReadKind::Listing, "pkg/data"), (ReadKind::File, "pkg/data/in.txt")];

struct Double {
    runs: AtomicU32,
    prints: Prints,
    /// The cargo rerun lines it prints besides its cfg (one cargo case each; empty: none).
    declared: &'static [u8],
}

impl crate::engine_scripts::ScriptRunner for Double {
    fn run(
        &self,
        root: &std::path::Path,
        name: blaze_drive::Name,
        kept: Option<crate::engine_scripts::KeptReads>,
        _: &[(blaze_drive::Input, &[u8])],
    ) -> crate::scripts::PooledScript {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let frame = blaze_mem::Frame::new(blaze_mem::Tag::Other).expect("script test frame");
        let mut recorded: std::vec::Vec<(std::string::String, Option<blaze_ids::ContentId>)> =
            std::vec::Vec::new();
        let mut flag = self.prints == Prints::Fixed;
        for (kind, path) in READS.iter() {
            let (_, _, answer) =
                reads::now(root, &NoStamps, Plant::None, *kind, path, None, &frame)
                    .expect("the double's read is answered");
            let word = match kind {
                ReadKind::File => "file",
                ReadKind::Listing => "dir",
                ReadKind::Stat => "stat",
                ReadKind::Git => "git",
            };
            recorded.push((format!("{word}:{path}"), (answer != reads::NONE).then_some(answer)));
            if *kind == ReadKind::File
                && answer == blaze_proc_macro::script_sandbox::file_answer(b"one\n")
            {
                flag = true;
            }
        }
        let pooled = |did: crate::scripts::Ran, checkout| crate::scripts::PooledScript {
            did: Ok(did),
            used: 0,
            ns: 0,
            checkout,
            unkept: None,
        };
        let Some((stage_plant, _)) = kept else {
            let mut words = std::vec::Vec::new();
            words.extend_from_slice(b"the double read the checkout on a path that keeps no reads");
            return pooled(
                crate::scripts::Ran::Failed {
                    what: "a member's build script read a checkout file the drive cannot name yet",
                    words,
                    hole: true,
                },
                reads::ReadList::new_in(blaze_own::testing::heap().shared()),
            );
        };
        let cells = reads::cells_of(
            recorded.iter().map(|(subject, digest)| (subject.as_str(), *digest)),
            stage_plant,
        )
        .expect("every read has a cell");
        let read_rows: std::vec::Vec<_> =
            cells.iter().map(|read| (read.name(), read.answer)).collect();
        let erased = blaze_own::Erased::new(std::alloc::Global);
        let mut printed: std::vec::Vec<u8> = std::vec::Vec::new();
        if flag {
            printed.extend_from_slice(b"cargo::rustc-cfg=pkg_flag\n");
        }
        printed.extend_from_slice(self.declared);
        let outputs = blaze_build_script::outputs::Outputs::read(
            &printed,
            "/out",
            blaze_build_script::instr::OutputLimits::DEFAULT,
            erased.handle(),
        )
        .expect("the double's output reads");
        match crate::scripts::outputs_record(
            name,
            &read_rows[..],
            crate::scripts::RanAs::Native,
            &outputs,
            "pkg",
        ) {
            made @ crate::scripts::Ran::Made(_) => pooled(made, cells),
            failed => pooled(failed, reads::ReadList::new_in(blaze_own::testing::heap().shared())),
        }
    }
}

fn double(prints: Prints) -> &'static Double {
    std::boxed::Box::leak(std::boxed::Box::new(Double {
        runs: AtomicU32::new(0),
        prints,
        declared: b"",
    }))
}

/// [`double`] printing `declared` too: cargo's rerun lines, one case each.
fn declaring(prints: Prints, declared: &'static [u8]) -> &'static Double {
    std::boxed::Box::leak(std::boxed::Box::new(Double {
        runs: AtomicU32::new(0),
        prints,
        declared,
    }))
}

fn world(text: &str) -> TestWorld {
    let io = TestWorld::new();
    write(&io, "Cargo.toml", "[workspace]\nmembers = [\"pkg\", \"app\"]\nresolver = \"2\"\n");
    write(
        &io,
        "pkg/Cargo.toml",
        "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n",
    );
    write(&io, "pkg/build.rs", "fn main() {\n    println!(\"cargo::rustc-cfg=pkg_flag\");\n}\n");
    write(&io, "pkg/src/lib.rs", "#[cfg(pkg_flag)]\npub fn f() -> u8 {\n    1\n}\n");
    write(&io, "pkg/data/in.txt", text);
    write(
        &io,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\npkg = { path = \"../pkg\" }\n",
    );
    write(&io, "app/src/lib.rs", "pub fn g() -> u8 {\n    pkg::f()\n}\n");
    io
}

type Ids = std::vec::Vec<(std::string::String, std::string::String)>;

/// One `engine-check` request from the stored answer, with `runner` for the scripts.
fn request(
    io: &TestWorld,
    runner: &'static Double,
) -> (Ids, engine_check::Checked, std::string::String) {
    let before = stdout(io).len();
    let (ids, checked) = crate::engine_scripts::with_runner(runner, || engine_from(io, 1, false));
    (ids, checked, stdout(io).split_off(before))
}

fn entered(checked: &engine_check::Checked, stage: blaze_engine::Stage) -> u32 {
    checked.stages[stage.index()].entered
}

/// Whether a group of the scripts stage was entered because the cell `of` moved.
fn entered_by(checked: &engine_check::Checked, of: blaze_drive::Name) -> bool {
    checked
        .because
        .iter()
        .any(|(group, _)| group.stage == blaze_engine::Stage::Scripts && group.definer == Some(of))
}

/// (a) the first request keeps the run's outputs: no "cannot name yet" note, the script ran
/// once, `app`'s body is checked and nothing is refused; (b) the second is certified, enters
/// nothing and runs no script.
#[test]
fn a_member_script_s_reads_keep_its_outputs_and_certify() {
    let io = world("one\n");
    let runner = double(Prints::Fixed);
    let (ids, checked, said) = request(&io, runner);
    assert!(!said.contains("cannot name yet"), "no hole for the script's reads: {said}");
    assert_eq!(runner.runs.load(Ordering::SeqCst), 1, "the script ran once");
    assert!(ids.is_empty(), "`app`'s call resolves under the script's cfg: {ids:?}\n{said}");
    assert!(checked.bodies.1 >= 1, "`app`'s body is checked: {:?}", checked.bodies.0);
    assert!(
        entered(&checked, blaze_engine::Stage::Scripts) >= 1,
        "the script and its reads' cells were entered"
    );
    let (_, again, said) = request(&io, runner);
    assert!(again.certified, "nothing moved: the certificate stands\n{said}");
    assert_eq!(again.entered, 0, "no task is entered");
    assert_eq!(runner.runs.load(Ordering::SeqCst), 1, "the script is not run again");
}

/// (c) an edit of `in.txt` enters the script, named by the file's cell; `app`'s body is entered
/// only when the outputs changed: not under `Fixed`, and under `ByBytes`, where `f` goes.
#[test]
fn an_edit_of_a_read_file_enters_the_script_and_only_what_its_outputs_move() {
    for prints in [Prints::Fixed, Prints::ByBytes] {
        let io = world("one\n");
        let runner = double(prints);
        let (ids, ..) = request(&io, runner);
        assert!(ids.is_empty(), "{prints:?}: the first answer is clean: {ids:?}");
        write(&io, "pkg/data/in.txt", "two\n");
        let (ids, checked, said) = request(&io, runner);
        assert_eq!(
            runner.runs.load(Ordering::SeqCst),
            2,
            "{prints:?}: the edit enters the script once\n{said}"
        );
        assert!(
            entered_by(&checked, reads::cell_name(ReadKind::File, "pkg/data/in.txt")),
            "{prints:?}: the cause names the file's cell: {:?}",
            checked
                .because
                .iter()
                .map(|(group, count)| (group.stage, group.cause, group.definer, *count))
                .collect::<std::vec::Vec<_>>()
        );
        let bodies = entered(&checked, blaze_engine::Stage::Bodies);
        match prints {
            Prints::Fixed => {
                assert_eq!(bodies, 0, "the outputs did not change: no body is entered\n{said}");
                assert!(ids.is_empty(), "the answer stands: {ids:?}");
            }
            Prints::ByBytes => {
                assert!(bodies >= 1, "the cfg went: `app`'s body is entered\n{said}");
                assert!(
                    !ids.is_empty(),
                    "`pkg::f` no longer exists, so `app`'s call is refused\n{said}"
                );
            }
        }
    }
}

/// (d) a file added under `pkg/data` enters the script (the listing moved); one added beside it
/// enters nothing, and the request is certified.
#[test]
fn a_file_added_under_the_listed_folder_enters_the_script_and_beside_it_nothing() {
    let io = world("one\n");
    let runner = double(Prints::Fixed);
    request(&io, runner);
    write(&io, "pkg/data/new.txt", "x\n");
    let (_, checked, said) = request(&io, runner);
    assert_eq!(
        runner.runs.load(Ordering::SeqCst),
        2,
        "the listing moved: the script runs again\n{said}"
    );
    assert!(
        entered_by(&checked, reads::cell_name(ReadKind::Listing, "pkg/data")),
        "the cause names the listing's cell"
    );
    write(&io, "pkg/beside.txt", "x\n");
    let (_, checked, said) = request(&io, runner);
    assert!(checked.certified, "a file no script read: certified\n{said}");
    assert_eq!(checked.entered, 0, "nothing is entered");
    assert_eq!(runner.runs.load(Ordering::SeqCst), 2, "the script is not run");
}

/// The profile's scripts counters line (engine_scripts.rs `ScriptsStage::profile`).
fn script_counters(io: &TestWorld) -> std::string::String {
    super::engine_check_tests::profile(io)
        .lines()
        .filter(|line| {
            line.contains("Scripts: given cells moved") || line.contains("Scripts: identical again")
        })
        .collect::<std::vec::Vec<_>>()
        .join("\n")
}

/// (f) A BODY EDIT IN ANOTHER CRATE ENTERS NO SCRIPT (the floor: 0 cells moved, 0 scripts
/// entered): `app`'s body moves, no read of `pkg`'s script does, so no `Given` cell moves, the
/// script is not run and the scripts stage enters nothing; the answer is a fresh world's.
/// CONTROL: an edit of the file the script reads enters it, and the profile names the run as
/// identical again (its outputs are `Fixed`), woken by that file's cell.
#[test]
fn a_body_edit_in_another_crate_enters_no_script() {
    let io = world("one\n");
    let runner = double(Prints::Fixed);
    request(&io, runner);
    write(&io, "app/src/lib.rs", "pub fn g() -> u8 {\n    pkg::f() + 1\n}\n");
    let (ids, checked, said) = request(&io, runner);
    assert_eq!(
        runner.runs.load(Ordering::SeqCst),
        1,
        "a body edit of `app` runs no script\n{said}"
    );
    assert_eq!(
        entered(&checked, blaze_engine::Stage::Scripts),
        0,
        "the scripts stage enters nothing\n{}",
        script_counters(&io)
    );
    assert!(
        script_counters(&io)
            .contains("given cells moved 0; scripts entered again 0; identical again 0"),
        "the counters at their floor:\n{}",
        script_counters(&io)
    );
    let fresh_world = world("one\n");
    write(&fresh_world, "app/src/lib.rs", "pub fn g() -> u8 {\n    pkg::f() + 1\n}\n");
    let (fresh, ..) = request(&fresh_world, double(Prints::Fixed));
    assert_eq!(ids, fresh, "the answer is a fresh world's");
    // CONTROL: the script's own read moved.
    write(&io, "pkg/data/in.txt", "two\n");
    let (_, _, said) = request(&io, runner);
    assert_eq!(
        runner.runs.load(Ordering::SeqCst),
        2,
        "the read file moved: the script runs\n{said}"
    );
    let counters = script_counters(&io);
    assert!(
        counters.contains("scripts entered again 1; identical again 1"),
        "the rerun made the same bytes and is counted:\n{counters}"
    );
    assert!(
        counters.contains("woken by") && counters.contains("pkg/data/in.txt"),
        "the run is named with the cell that woke it:\n{counters}"
    );
}

/// (g) THE THREE CARGO CASES, ONE RULE: the real reads win (the sandbox's, engine_script_reads.rs),
/// and a script's `rerun-if-changed` and `rerun-if-env-changed` lines are dropped
/// (blaze-build-script outputs.rs), so its record is the same in every case. For each case: an
/// edit of the file the script READ enters it (where cargo, under `rerun-if-changed=other.txt`,
/// would miss it), and an edit of the file it only DECLARED enters nothing (where cargo would
/// rerun). The env case has no host variable to move: a script's environment is keyed whole
/// (blaze-build-script env.rs), so it moves only with the script's key.
#[test]
fn the_real_reads_decide_in_every_cargo_case() {
    let cases: [(&str, &'static [u8]); 3] = [
        ("none declared", b""),
        ("rerun-if-changed", b"cargo::rerun-if-changed=other.txt\n"),
        ("rerun-if-env-changed", b"cargo::rerun-if-env-changed=PKG_KNOB\n"),
    ];
    let mut answers = std::vec::Vec::new();
    for (case, declared) in cases {
        let io = world("one\n");
        write(&io, "pkg/other.txt", "a\n");
        let runner = declaring(Prints::Fixed, declared);
        let (first, ..) = request(&io, runner);
        answers.push(first);
        write(&io, "pkg/other.txt", "b\n");
        let (_, checked, said) = request(&io, runner);
        assert_eq!(
            runner.runs.load(Ordering::SeqCst),
            1,
            "{case}: a file the script never read enters nothing\n{said}"
        );
        assert!(checked.certified, "{case}: certified\n{said}");
        write(&io, "pkg/data/in.txt", "two\n");
        let (_, _, said) = request(&io, runner);
        assert_eq!(
            runner.runs.load(Ordering::SeqCst),
            2,
            "{case}: the file it read enters it\n{said}"
        );
    }
    assert!(
        answers.windows(2).all(|two| two[0] == two[1]),
        "the declared lines change no answer: {answers:?}"
    );
}

mod same_wave_given_conflict {
    use super::super::{Phases, View, print};
    use super::{AtomicU32, Ordering, TestWorld, engine_check, reads, write};

    struct SharedCellRunner {
        call: AtomicU32,
        diverge: bool,
    }

    impl crate::engine_scripts::ScriptRunner for SharedCellRunner {
        fn run(
            &self,
            _root: &std::path::Path,
            name: blaze_drive::Name,
            kept: Option<crate::engine_scripts::KeptReads>,
            _: &[(blaze_drive::Input, &[u8])],
        ) -> crate::scripts::PooledScript {
            let n = self.call.fetch_add(1, Ordering::SeqCst);
            let answer = if self.diverge && n > 0 {
                blaze_proc_macro::script_sandbox::file_answer(b"mutated-mid-wave\n")
            } else {
                blaze_proc_macro::script_sandbox::file_answer(b"initial\n")
            };
            let (plant, _) = kept.expect("kept reads");
            let cells =
                reads::cells_of(core::iter::once(("file:pkg/data/in.txt", Some(answer))), plant)
                    .expect("cell");
            let read_rows: std::vec::Vec<_> =
                cells.iter().map(|read| (read.name(), read.answer)).collect();
            let erased = blaze_own::Erased::new(std::alloc::Global);
            let outputs = blaze_build_script::outputs::Outputs::read(
                b"cargo::rustc-cfg=pkg_flag\n",
                "/out",
                blaze_build_script::instr::OutputLimits::DEFAULT,
                erased.handle(),
            )
            .expect("outputs");
            let did = crate::scripts::outputs_record(
                name,
                &read_rows[..],
                crate::scripts::RanAs::Native,
                &outputs,
                "pkg",
            );
            crate::scripts::PooledScript {
                did: Ok(did),
                used: 0,
                ns: 0,
                checkout: cells,
                unkept: None,
            }
        }
    }

    fn two_script_world(_seed: u64) -> TestWorld {
        let io = TestWorld::new();
        write(&io, "Cargo.toml", "[workspace]\nmembers = [\"pkg\", \"app\"]\nresolver = \"2\"\n");
        write(
            &io,
            "pkg/Cargo.toml",
            "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n",
        );
        write(&io, "pkg/build.rs", "fn main() {}\n");
        write(&io, "pkg/data/in.txt", "initial\n");
        write(&io, "pkg/src/lib.rs", "#[cfg(pkg_flag)]\npub fn f() -> u8 { 1 }\n");
        write(
            &io,
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n\n[dependencies]\npkg = { path = \"../pkg\" }\n",
        );
        write(&io, "app/build.rs", "fn main() {}\n");
        write(&io, "app/src/lib.rs", "pub fn g() -> u8 { pkg::f() }\n");
        io
    }

    fn run_check(
        io: &TestWorld,
        runner: &'static SharedCellRunner,
    ) -> Result<engine_check::Checked, crate::CliError> {
        crate::engine_scripts::with_runner(runner, || {
            let opts = super::super::engine_check_tests::opts(io, 1, false);
            let frame = opts.frame;
            let mut out = std::vec::Vec::new();
            let mut err = std::vec::Vec::new();
            let mut phases = super::super::engine_check_tests::boxed(Phases::new);
            let mut shown =
                print::Shown::new(blaze_report::frame::Caps::LINES, View::Person, "/ws", frame);
            engine_check::check(io.root(), opts, &mut shown, &mut phases, &mut out, &mut err)
        })
    }

    #[test]
    fn diverging_same_wave_given_reports_changed_instead_of_engine_two_values() {
        static RUNNER: SharedCellRunner =
            SharedCellRunner { call: AtomicU32::new(0), diverge: true };
        let io = two_script_world(91);
        let Err(err) = run_check(&io, &RUNNER) else {
            panic!("diverging same-wave Given must fail with Changed");
        };
        match err {
            crate::CliError::Changed { .. } => {}
            other => panic!("expected CliError::Changed, got: {other:?}"),
        }
    }

    #[test]
    fn matching_same_wave_given_deduplicates_cleanly() {
        static RUNNER: SharedCellRunner =
            SharedCellRunner { call: AtomicU32::new(0), diverge: false };
        let io = two_script_world(92);
        run_check(&io, &RUNNER).expect("matching same-wave Given across two scripts must succeed");
        assert_eq!(RUNNER.call.load(Ordering::SeqCst), 2, "both scripts ran in the wave");
    }
}

mod parallel {
    use super::{TestWorld, engine_from, reads, stdout, write};
    use blaze_build_script::env::{DepMetadata, Given, PackageFacts, env};
    use blaze_drive::{Kind, Name};
    use core::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    fn script(package: &str) -> Name {
        Name::new(
            Kind::Script,
            blaze_world::script_subject(
                package,
                "0.1.0",
                blaze_world::Side::Target,
                &[],
                blaze_own::testing::heap().alloc(),
            ),
        )
    }

    struct Runner {
        a: Name,
        b: Name,
        missing: AtomicU32,
        ran: Mutex<Vec<Name>>,
        spans: Mutex<Vec<(Name, Instant, Instant)>>,
    }

    impl Runner {
        fn new() -> &'static Self {
            Box::leak(Box::new(Self {
                a: script("a"),
                b: script("b"),
                missing: AtomicU32::new(0),
                ran: Mutex::new(Vec::new()),
                spans: Mutex::new(Vec::new()),
            }))
        }

        fn take_runs(&self) -> Vec<Name> {
            std::mem::take(&mut *self.ran.lock().expect("runs lock"))
        }
    }

    impl crate::engine_scripts::ScriptRunner for Runner {
        fn run(
            &self,
            root: &std::path::Path,
            name: Name,
            kept: Option<crate::engine_scripts::KeptReads>,
            producers: &[(blaze_drive::Input, &[u8])],
        ) -> crate::scripts::PooledScript {
            use crate::engine_script_reads::{ReadKind, ReadList};
            let start = Instant::now();
            self.ran.lock().expect("runs lock").push(name);
            let frame = blaze_mem::Frame::new(blaze_mem::Tag::Other).expect("script frame");
            let erased = blaze_own::Erased::new(std::alloc::Global);
            let mut checkout = ReadList::new_in(blaze_own::testing::heap().shared());
            if name == self.a || name == self.b {
                let path = if name == self.a { "a/input" } else { "b/input" };
                let (_, _, answer) = reads::now(
                    root,
                    &super::NoStamps,
                    crate::sweep::Plant::None,
                    ReadKind::File,
                    path,
                    None,
                    &frame,
                )
                .expect("read input");
                if name == self.a
                    && answer == blaze_proc_macro::script_sandbox::file_answer(b"fail")
                {
                    return crate::scripts::PooledScript {
                        did: Ok(crate::scripts::Ran::Failed {
                            what: "a build script failed",
                            words: b"fixture producer a refused its input".to_vec(),
                            hole: true,
                        }),
                        ns: 0,
                        used: 0,
                        checkout,
                        unkept: None,
                    };
                }
                let subject = format!("file:{path}");
                checkout = reads::cells_of(
                    [(subject.as_str(), Some(answer))].into_iter(),
                    kept.expect("script reads").0,
                )
                .expect("read cells");
            } else {
                std::thread::sleep(Duration::from_millis(40));
            }
            let printed: &[u8] = if name == self.a {
                b"cargo::metadata=answer=42\n"
            } else if name == self.b {
                let mut deps = Vec::new();
                for (_, bytes) in producers.iter().filter(|(input, _)| input.name == self.a) {
                    let (_, bytes) = crate::scripts::payload_parts(bytes).expect("producer record");
                    let record = blaze_build_script::outputs::OutputsRef::open(bytes)
                        .expect("producer outputs");
                    deps.extend(record.metadata().map(|(key, value)| DepMetadata {
                        links: "a",
                        key,
                        value,
                    }));
                }
                let given = Given {
                    package: PackageFacts {
                        name: "b",
                        version: "0.1.0",
                        ..PackageFacts::default()
                    },
                    seen: blaze_expand::seen::SeenRoot::Member { dir: "b" },
                    features: &[],
                    target_cfg: &[],
                    host: crate::graph::TRIPLE,
                    target: crate::graph::TRIPLE,
                    deps: &deps,
                };
                if env(&given, erased.handle()).get("DEP_A_ANSWER") == Some("42") {
                    b"cargo::rustc-cfg=received_42\n"
                } else {
                    self.missing.fetch_add(1, Ordering::SeqCst);
                    b""
                }
            } else {
                b""
            };
            let outputs = blaze_build_script::outputs::Outputs::read(
                printed,
                "/out",
                blaze_build_script::instr::OutputLimits::DEFAULT,
                erased.handle(),
            )
            .expect("script output");
            let mut reads: Vec<_> =
                checkout.iter().map(|read| (read.name(), read.answer)).collect();
            reads.extend(producers.iter().map(|(input, _)| (input.name, input.out)));
            let did = crate::scripts::outputs_record(
                name,
                &reads,
                crate::scripts::RanAs::Native,
                &outputs,
                "fixture",
            );
            self.spans.lock().expect("spans lock").push((name, start, Instant::now()));
            crate::scripts::PooledScript { did: Ok(did), ns: 0, used: 0, checkout, unkept: None }
        }
    }

    fn workspace() -> TestWorld {
        let io = TestWorld::new();
        write(
            &io,
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\", \"d\"]\nresolver = \"2\"\n",
        );
        for package in ["a", "b", "c", "d"] {
            let mut manifest = format!(
                "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n"
            );
            if package == "a" {
                manifest.push_str("links = \"a\"\n");
            }
            if package == "b" {
                manifest.push_str("[dependencies]\na = { path = \"../a\" }\n");
            }
            write(&io, &format!("{package}/Cargo.toml"), &manifest);
            write(&io, &format!("{package}/src/lib.rs"), "pub fn value() -> u8 { 1 }\n");
            write(&io, &format!("{package}/build.rs"), "fn main() {}\n");
        }
        write(&io, "a/input", "first");
        write(&io, "b/input", "first");
        io
    }

    fn checked(
        io: &TestWorld,
        runner: &'static Runner,
        workers: u32,
    ) -> (crate::engine_check::Checked, String) {
        let before = stdout(io).len();
        let (_, checked) =
            crate::engine_scripts::with_runner(runner, || engine_from(io, workers, false));
        (checked, stdout(io).split_off(before))
    }

    #[test]
    fn ready_scripts_overlap_and_publish_the_serial_records_and_lines() {
        let serial = workspace();
        let parallel = workspace();
        let one = Runner::new();
        let many = Runner::new();
        let (single, single_lines) = checked(&serial, one, 1);
        let (multi, multi_lines) = checked(&parallel, many, 3);
        assert_eq!(one.missing.load(Ordering::SeqCst), 0);
        assert_eq!(many.missing.load(Ordering::SeqCst), 0);
        assert_eq!(single.records.digest(), multi.records.digest(), "serial and parallel records");
        let stable = |lines: &str| {
            lines
                .lines()
                .map(|line| {
                    line.split(" · ")
                        .filter(|part| !part.ends_with(" ms"))
                        .collect::<Vec<_>>()
                        .join(" · ")
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            stable(&single_lines),
            stable(&multi_lines),
            "serial and parallel printed bytes apart from wall time"
        );
        assert_eq!(one.take_runs().len(), 4);
        assert_eq!(many.take_runs().len(), 4);
        let spans = many.spans.lock().expect("spans lock");
        let a = spans.iter().find(|(name, ..)| *name == many.a).expect("a ran");
        let b = spans.iter().find(|(name, ..)| *name == many.b).expect("b ran");
        assert!(a.2 <= b.1, "dependent b waits for a's metadata");
    }

    #[test]
    fn a_links_reader_stands_on_equal_output_and_resumes_after_producer_recovery() {
        let io = workspace();
        let runner = Runner::new();
        checked(&io, runner, 3);
        runner.take_runs();
        write(&io, "b/input", "changed");
        checked(&io, runner, 3);
        let runs = runner.take_runs();
        assert!(runs.contains(&runner.b) && !runs.contains(&runner.a), "{runs:?}");
        write(&io, "a/input", "second");
        checked(&io, runner, 3);
        let runs = runner.take_runs();
        assert!(runs.contains(&runner.a) && !runs.contains(&runner.b), "{runs:?}");
        write(&io, "a/input", "fail");
        let (_, lines) = checked(&io, runner, 3);
        assert!(lines.contains("fixture producer a refused its input"), "{lines}");
        assert!(!runner.take_runs().contains(&runner.b), "b cannot read failed metadata");
        write(&io, "a/input", "recovered");
        checked(&io, runner, 3);
        let runs = runner.take_runs();
        assert!(runs.contains(&runner.a) && runs.contains(&runner.b), "{runs:?}");
        assert_eq!(runner.missing.load(Ordering::SeqCst), 0);
    }

    fn macro_workspace() -> TestWorld {
        let io = TestWorld::new();
        write(
            &io,
            "Cargo.toml",
            "[workspace]\nmembers = [\"pm\", \"app\", \"free0\", \"free1\", \"free2\", \"free3\"]\nresolver = \"2\"\n",
        );
        write(
            &io,
            "pm/Cargo.toml",
            "[package]\nname = \"pm\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\nproc-macro = true\n",
        );
        write(&io, "pm/src/lib.rs", "pub fn nothing() {}\n");
        write(
            &io,
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\npm = { path = \"../pm\" }\n",
        );
        write(&io, "app/src/lib.rs", "pub fn uses_pm() -> u8 { 1 }\n");
        for at in 0..4 {
            let package = format!("free{at}");
            write(
                &io,
                &format!("{package}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
                ),
            );
            write(&io, &format!("{package}/src/lib.rs"), "pub fn free() -> u8 { 1 }\n");
        }
        io
    }

    #[test]
    fn proc_macro_free_names_overlap_pending_macro_module_and_match_serial_bytes() {
        use blaze_engine::Stage;
        struct MacroFixture;
        impl crate::engine_scripts::ScriptRunner for MacroFixture {
            fn run(
                &self,
                _: &std::path::Path,
                name: Name,
                _: Option<crate::engine_scripts::KeptReads>,
                _: &[(blaze_drive::Input, &[u8])],
            ) -> crate::scripts::PooledScript {
                panic!("no build.rs scripts: {name}");
            }
        }
        static RUNNER: MacroFixture = MacroFixture;
        let check = |io: &TestWorld, workers| {
            let shelf = super::super::install_shelf(
                io.home(),
                blaze_world::fixture::shelf_with_macro_side(
                    crate::graph::TRIPLE,
                    blaze_world::fixture::STD,
                    super::super::SHELF_CFG,
                    super::super::SHELF_CFG,
                    blaze_own::testing::heap().alloc(),
                ),
            );
            let mut opts = super::super::engine_check_tests::opts(io, workers, false);
            opts.toolchain = shelf;
            crate::engine_scripts::with_runner(&RUNNER, || {
                super::super::engine_check_tests::engine_opts(io, opts)
            })
        };
        let serial = macro_workspace();
        let parallel = macro_workspace();
        let (one_ids, one) = check(&serial, 1);
        let (many_ids, many) = check(&parallel, 4);
        assert_eq!(
            one.failures, many.failures,
            "unavailable native macro modules must not change the independent crates' answer"
        );
        assert_eq!(one_ids, many_ids, "serial and parallel findings");
        assert_eq!(one.records.digest(), many.records.digest(), "serial and parallel records");
        assert_eq!(one.status, many.status, "serial and parallel status");
        assert!(one.stages[Stage::Names.index()].entered >= 6);
        assert!(many.stages[Stage::Names.index()].entered >= 6);
        let stable = |text: String| {
            text.lines()
                .map(|line| {
                    line.split(" · ")
                        .filter(|part| !part.ends_with(" ms"))
                        .collect::<Vec<_>>()
                        .join(" · ")
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            stable(stdout(&serial)),
            stable(stdout(&parallel)),
            "printed diagnostics independent of scheduling"
        );
    }

    #[test]
    fn stage_wall_spans_gaps_and_overlap_counts_only_jointly_busy_time() {
        use blaze_drive::{Kind, Name};
        use blaze_engine::{Phase, Stage};

        let name = |package| {
            Name::new(
                Kind::Script,
                blaze_world::script_subject(
                    package,
                    "0.1.0",
                    blaze_world::Side::Target,
                    &[],
                    blaze_own::testing::heap().alloc(),
                ),
            )
        };
        const SEC: u64 = 1_000_000_000;
        let mut times = crate::engine_times::Times::new_in(blaze_own::testing::heap().shared());
        times.interval(name("a"), 3 * SEC, 5 * SEC);
        times.interval(name("b"), 0, 2 * SEC);
        times.interval(name("c"), 4 * SEC, 6 * SEC);
        let scripts = times.fold(Phase::new(Stage::Scripts, 0), 0, 10 * SEC, 0, 0);
        times.interval(name("d"), SEC, 3 * SEC);
        times.interval(name("e"), 2 * SEC, 5 * SEC);
        let first = times.fold(Phase::new(Stage::Names, 0), 0, 10 * SEC, 0, 0);
        times.interval(name("f"), 8 * SEC, 9 * SEC);
        let last = times.fold(Phase::new(Stage::Names, 1), 0, 10 * SEC, 0, 0);
        let mut phases = [scripts, first, last];
        let accounts = times.finish(&mut phases, core::num::NonZeroU32::MIN);
        let mut text = String::new();
        crate::engine_times::write(
            &phases,
            &accounts,
            core::num::NonZeroU32::MIN,
            &|_, _| false,
            &mut text,
        )
        .expect("format phase times");
        let wall = |name: &str| {
            text.lines()
                .find(|line| line.trim_start().starts_with(name))
                .unwrap()
                .split_whitespace()
                .nth(2)
                .unwrap()
                .parse::<f64>()
                .unwrap()
        };
        assert_eq!(wall("Scripts:"), 6000.0, "first script start to last script end\n{text}");
        assert_eq!(
            wall("Names:"),
            8000.0,
            "first names start to last names end, including gaps\n{text}"
        );
        assert!(
            text.lines().any(|line| line == "Names ran 3.0 s beside Scripts"),
            "jointly busy in [1,2) and [3,5)\n{text}"
        );
    }
}

mod status_after {
    use super::{TestWorld, engine_from, reads, stdout, write};
    use core::sync::atomic::{AtomicU32, Ordering};
    use std::path::PathBuf;

    const ASKED: &str = "git:\nstatus --porcelain --untracked-files=no";

    struct StatusRunner {
        root: PathBuf,
        runs: AtomicU32,
    }

    impl StatusRunner {
        fn tree(&self) -> blaze_proc_macro::script_sandbox::Tree {
            use blaze_proc_macro::script_sandbox::{RealRoot, dir_tree};
            dir_tree(&RealRoot::resolve(&self.root).expect("absolute checkout"))
        }
    }

    impl crate::engine_scripts::ScriptRunner for StatusRunner {
        fn checkout_tree(&self) -> Option<blaze_proc_macro::script_sandbox::Tree> {
            Some(self.tree())
        }

        fn run(
            &self,
            _: &std::path::Path,
            name: blaze_drive::Name,
            kept: Option<crate::engine_scripts::KeptReads>,
            _: &[(blaze_drive::Input, &[u8])],
        ) -> crate::scripts::PooledScript {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let (plant, view) = kept.expect("script reads kept");
            let tree = self.tree();
            let recorded: Vec<_> = ["git-scope:pkg", ASKED]
                .into_iter()
                .map(|subject| {
                    (
                        subject,
                        blaze_proc_macro::script_sandbox::answer_now(&tree, subject)
                            .expect("supported git question"),
                    )
                })
                .collect();
            let mut checkout = reads::cells_of(core::iter::empty(), plant).expect("empty reads");
            reads::collect_reads(recorded.into_iter(), plant, view, &mut checkout)
                .expect("status read");
            let cells: Vec<_> = checkout.iter().map(|read| (read.name(), read.answer)).collect();
            let erased = blaze_own::Erased::new(std::alloc::Global);
            let outputs = blaze_build_script::outputs::Outputs::read(
                b"cargo::rustc-cfg=pkg_flag\n",
                "/out",
                blaze_build_script::instr::OutputLimits::DEFAULT,
                erased.handle(),
            )
            .expect("script output");
            let did = crate::scripts::outputs_record(
                name,
                &cells,
                crate::scripts::RanAs::Native,
                &outputs,
                "a member 0.1.0",
            );
            crate::scripts::PooledScript { did: Ok(did), ns: 0, used: 0, checkout, unkept: None }
        }
    }

    fn world(pad: usize) -> (TestWorld, &'static StatusRunner) {
        let io = TestWorld::new();
        write(&io, "Cargo.toml", "[workspace]\nmembers = [\"pkg\", \"app\"]\nresolver = \"2\"\n");
        write(
            &io,
            "pkg/Cargo.toml",
            "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n",
        );
        write(&io, "pkg/build.rs", "fn main() {}\n");
        write(&io, "pkg/src/lib.rs", "#[cfg(pkg_flag)] pub fn f() -> u8 { 1 }\n");
        write(
            &io,
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n\n[dependencies]\npkg = { path = \"../pkg\" }\n",
        );
        write(&io, "app/build.rs", "fn main() {}\n");
        write(&io, "app/src/lib.rs", "pub fn g() -> u8 { pkg::f() }\n");
        write(&io, "f", "a\n");
        for at in 0..pad {
            write(&io, &format!("pad/{at}"), "unrelated\n");
        }
        for args in [
            vec!["init", "-q"],
            vec!["add", "f"],
            vec![
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "initial",
            ],
        ] {
            let result = std::process::Command::new("git")
                .args(args)
                .current_dir(io.root())
                .output()
                .expect("git command");
            assert!(
                result.status.success(),
                "git fixture: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let runner = Box::leak(Box::new(StatusRunner {
            root: io.root().to_path_buf(),
            runs: AtomicU32::new(0),
        }));
        (io, runner)
    }

    fn command(
        io: &TestWorld,
        runner: &'static StatusRunner,
    ) -> (crate::engine_check::Checked, String) {
        let before = stdout(io).len();
        let (ids, checked) =
            crate::engine_scripts::with_runner(runner, || engine_from(io, 1, false));
        let said = stdout(io).split_off(before);
        assert!(ids.is_empty(), "{ids:?}\n{said}");
        (checked, said)
    }

    #[test]
    fn the_previous_status_answer_is_found_at_every_place() {
        for pad in 0..12 {
            let (io, runner) = world(pad);
            let (first, said) = command(&io, runner);
            let first_status = first.sweep.status.expect("initial status");
            assert_eq!(first_status.questions, 1, "{first_status:?}\n{said}");
            assert_eq!(runner.runs.load(Ordering::SeqCst), 2, "{said}");
            write(&io, "f", "b\n");
            write(&io, "app/src/lib.rs", "pub fn g() -> u8 { pkg::f() + 1 }\n");
            let (second, said) = command(&io, runner);
            let status = second.sweep.status.expect("edited status");
            assert_eq!(status.coverage, Ok(1), "pad {pad}: {status:?}\n{said}");
            assert_eq!(runner.runs.load(Ordering::SeqCst), 4, "pad {pad}: {said}");
            write(&io, "f", "c\n");
            write(&io, "app/src/lib.rs", "pub fn g() -> u8 { pkg::f() + 2 }\n");
            let (third, said) = command(&io, runner);
            let status = third.sweep.status.expect("next status");
            assert_eq!(status.coverage, Ok(1), "pad {pad}: {status:?}\n{said}");
            assert_eq!(runner.runs.load(Ordering::SeqCst), 4, "unchanged status: {said}");
        }
    }
}
