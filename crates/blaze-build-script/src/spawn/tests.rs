//! Spawn record, guest memory and Linux ABI invariants.

use blaze_own::cap::VecCompat;
use core::str::FromStr;
use core::fmt::Write as _;

use blaze_ids::ContentId;
use blaze_own::cap::{String, Vec};
use blaze_own::Alloc;
use blaze_own::DropWith;
use blaze_sim::{Config, Tape, check};

use super::guarded::{GuardedString, GuardedVec};
use super::{
    Executor, Files, Input, MACHINE_V1, Machine, Malformed, NoSandbox, Off, Personality, RequestError, Seen,
    SpawnAnswer, SpawnRefused, SpawnRequest, Status, Tool, Written, fixed_env,
};

fn g() -> Alloc<'static> {
    blaze_own::testing::heap().alloc()
}

/// Construct fields for the public records shared with the proc-macro executor.
pub(super) fn s(text: &str) -> String {
    {  String::from(text) }
}

fn named(prefix: &str, n: u32) -> String {
    let mut name = GuardedString::from_str_in(prefix, g());
    write!(name, "{n}").expect("blaze-spawn tests: writing a number into a String does not fail");
    s(name.as_str())
}

fn id(n: u64) -> ContentId {
    ContentId::of("blaze-spawn test", &n.to_le_bytes())
}

fn tool(name: &str) -> Tool {
    let mut guest_path = s("/t/");
    {  guest_path.push_str(name) }
    let len = u64::try_from(name.len()).expect("tool name length fits in u64");
    Tool { name: s(name), digest: id(len).0, guest_path }
}

pub(super) fn list<T>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    { let alloc = g();
        let mut out = Vec::new();
        out.extend(items);
        out
    }
}

/// The 13 fields in declared order, as `base` changes them.
const FIELDS: [&str; 13] = [
    "step",
    "personality",
    "machine",
    "userland",
    "program",
    "tools",
    "args",
    "env",
    "cwd",
    "stdin",
    "reads",
    "writes",
    "present",
];

/// One fixed request (a `perl` run), with field `change` (an index into `FIELDS`) given another
/// value.
fn base(change: Option<usize>) -> SpawnRequest {
    let c = |field: usize| change == Some(field);
    ({ let alloc = g();
        SpawnRequest::new(
            id(if c(0) { 1 } else { 0 }),
            if c(1) { Personality::Linux } else { Personality::Xnu },
            if c(2) { Machine { cpus: 2, ..MACHINE_V1 } } else { MACHINE_V1 },
            id(if c(3) { 11 } else { 10 }),
            tool(if c(4) { "cc" } else { "perl" }),
            list([tool(if c(5) { "make" } else { "sh" })]),
            list([s(if c(6) { "-x" } else { "-e" })]),
            list([(s("CC"), s(if c(7) { "clang" } else { "cc" }))]),
            s(if c(8) { "/w/sub" } else { "/w" }),
            list(if c(9) { *b"b" } else { *b"a" }),
            list([Input::File { path: s("/r/a"), digest: id(if c(10) { 2 } else { 1 }) }]),
            list([s(if c(11) { "/out" } else { "/w" })]),
            list([(s("/w/a"), id(if c(12) { 4 } else { 3 }))]),
            alloc,
        )
    })
    .expect("blaze-spawn tests: the base request is well formed")
}

/// A request around `env` and `writes`, every other field fixed.
fn request_with(
     env: Vec<(String, String)>,
     writes: Vec<String>,
) -> Result<SpawnRequest, RequestError> {
    { let alloc = g();
        SpawnRequest::new(
            id(0),
            Personality::Xnu,
            MACHINE_V1,
            id(10),
            tool("perl"),
            list([tool("sh"), tool("cc")]),
            list([s("-e")]),
            env,
            s("/w"),
            list([]),
            list([]),
            writes,
            list([]),
            alloc,
        )
    }
}

/// A short text, non-ASCII and the separators among its letters.
fn draw_text(tape: &Tape) -> String {
    const LETTERS: [char; 7] = ['a', 'z', '=', ' ', '/', 'é', '\u{1F600}'];
    let mut text = s("");
    for _ in 0..tape.int_in(0u32..=6, "text length") {
        {  text.push(LETTERS[tape.index(LETTERS.len(), "letter")]) }
    }
    text
}

/// A drawn environment: unique names, any values, in a drawn order.
fn draw_env(tape: &Tape) -> Vec<(String, String)> {
    let mut env = list((0..tape.int_in(0u32..=6, "env length")).map(|n| (named("V", n), draw_text(tape))));
    if tape.coin("restate TZ") {
        {  env.push((s("TZ"), s("UTC0"))) }
    }
    tape.shuffle(&mut env, "env order");
    env
}

/// A drawn request: every list unique by its key and in a drawn order.
fn draw_request(tape: &Tape) -> SpawnRequest {
    let mut tools = list((0..tape.int_in(0u32..=4, "tools")).map(|n| {
        let name = named("t", n);
        let entry = tool(&name);
        drop(name);
        entry
    }));
    tape.shuffle(&mut tools, "tools order");
    let args = list((0..tape.int_in(0u32..=4, "args")).map(|_| draw_text(tape)));
    let mut stdin = list(core::iter::repeat_n(0u8, tape.int_in(0usize..=16, "stdin length")));
    tape.fill(&mut stdin, "stdin");
    let mut reads = list((0..tape.int_in(0u32..=4, "reads")).map(|n| {
        let (path, digest) = (named("/r/", n), id(tape.int::<u64>("read digest")));
        if tape.coin("tree") { Input::Tree { path, digest } } else { Input::File { path, digest } }
    }));
    tape.shuffle(&mut reads, "reads order");
    let mut writes = list((0..tape.int_in(0u32..=3, "writes")).map(|n| named("/w/", n)));
    tape.shuffle(&mut writes, "writes order");
    let mut present = list((0..tape.int_in(0u32..=3, "present")).map(|n| {
        (named("/w/p", n), id(tape.int::<u64>("present digest")))
    }));
    tape.shuffle(&mut present, "present order");
    ({ let alloc = g();
        SpawnRequest::new(
            id(tape.int::<u64>("step")),
            if tape.coin("linux") { Personality::Linux } else { Personality::Xnu },
            Machine { cpus: tape.int_in(1u16..=64, "cpus"), page: 16384, memory: tape.int::<u64>("memory").max(16384) },
            id(tape.int::<u64>("userland")),
            tool("perl"),
            tools,
            args,
            draw_env(tape),
            s("/w"),
            stdin,
            reads,
            writes,
            present,
            alloc,
        )
    })
    .expect("blaze-spawn tests: a drawn request is well formed")
}

fn encoded_request(request: &SpawnRequest) -> GuardedVec<u8> {
    let mut out = GuardedVec::new_in(g());
    request.encode(&mut out).expect("encode request");
    out
}

fn encoded_answer(answer: &SpawnAnswer) -> Vec<u8> {
    let mut out = Vec::new();
    { let alloc = g(); answer.encode(&mut out, alloc) }
    out
}

/// Prints `test tests::a_request_round_trips ... ok`. Any request through `new`, `encode`,
/// `decode`, `encode` gives equal bytes and an equal request; a decode that drops or reorders a
/// field fails it.
#[test]
fn a_request_round_trips() {
    check(Config::cases(64), |tape| {
        let request = draw_request(tape);
        let first = encoded_request(&request);
        assert_eq!(request.key(g()), ContentId::of("blaze v2 spawn request 1", first.as_slice()));
        let decoded = { let alloc = g(); SpawnRequest::decode(first.as_slice(), alloc) }.expect("blaze-spawn: a canonical request decodes");
        assert_eq!(decoded, request, "the decoded request is the request");
        assert_eq!(encoded_request(&decoded), first, "the decoded request encodes to the same bytes");
        drop(decoded);
        drop(request);
    });
}

#[test]
fn guest_machine_needs_a_cpu_and_at_least_one_power_of_two_page() {
    let mut request = base(None);
    request.machine.memory = u64::from(request.machine.page);
    let decoded = { let alloc = g(); SpawnRequest::decode(encoded_request(&request).as_slice(), alloc) }
        .expect("a guest with one page has valid geometry");
    assert_eq!(decoded.machine, request.machine);
    drop(decoded);

    for machine in [
        Machine { cpus: 0, ..MACHINE_V1 },
        Machine { page: 0, ..MACHINE_V1 },
        Machine { page: 4095, ..MACHINE_V1 },
        Machine { memory: 16383, ..MACHINE_V1 },
    ] {
        request.machine = machine;
        let err = { let alloc = g(); SpawnRequest::decode(encoded_request(&request).as_slice(), alloc) }
            .expect_err("invalid geometry must be refused");
        assert_eq!(err, Malformed::NotCanonical { field: "machine" });
    }
    drop(request);
}

#[test]
fn exec_strings_preserve_guest_argument_and_environment_boundaries() {
    for (name, value) in [("", "x"), ("A=B", "x"), ("A\0B", "x"), ("A", "x\0y")] {
        let invalid = request_with(list([(s(name), s(value))]), list([]))
            .expect_err("the constructor must reject ambiguous environment entries");
        assert!(matches!(&invalid, RequestError::Path { what: "env", .. }));
        drop(invalid);

        let mut request = request_with(list([]), list([])).expect("fixed environment");
        { let alloc = g(); request.env.insert(0, (s(name), s(value))) }
        let err = { let alloc = g(); SpawnRequest::decode(encoded_request(&request).as_slice(), alloc) }
            .expect_err("ambiguous environment entry");
        assert_eq!(err, Malformed::NotCanonical { field: "env" });
        drop(request);
    }

    let mut request = base(None);
    {  request.args.push(s("x\0y")) }
    let err = { let alloc = g(); SpawnRequest::decode(encoded_request(&request).as_slice(), alloc) }
        .expect_err("an argument cannot contain an interior NUL");
    assert_eq!(err, Malformed::NotCanonical { field: "args" });
    drop(request);
}

/// The first field whose change leaves `key` unchanged, or `None` when every field moves it.
fn missed(key: impl Fn(&mut SpawnRequest) -> ContentId) -> Option<&'static str> {
    let key_of = |change| {
        let mut request = base(change);
        let digest = key(&mut request);
        drop(request);
        digest
    };
    let of_base = key_of(None);
    (0..FIELDS.len()).find(|&field| key_of(Some(field)) == of_base).map(|field| FIELDS[field])
}

/// Prints `test tests::the_key_covers_every_field ... ok`. Each of the 13 fields changed alone
/// gives another key (rule 21: a key covers every input). The control: a key function written
/// here that skips `stdin` is caught, naming `stdin`.
#[test]
fn the_key_covers_every_field() {
    assert_eq!(missed(the_key), None, "every field is in the key");
    assert_eq!(missed(planted_key_without_stdin), Some("stdin"), "the planted key that skips stdin is caught");
}

fn the_key(request: &mut SpawnRequest) -> ContentId {
    request.key(g())
}

/// PLANTED: a key function that skips `stdin`.
fn planted_key_without_stdin(request: &mut SpawnRequest) -> ContentId {
    request.stdin.clear();
    request.key(g())
}

/// Prints `test tests::env_order_does_not_change_the_key ... ok`. An environment given in any
/// order is one request with one key (rule 25: no key holds the caller's order).
#[test]
fn env_order_does_not_change_the_key() {
    check(Config::cases(64), |tape| {
        let env = draw_env(tape);
        let mut shuffled = list(env.iter().map(|(name, value)| (s(name), s(value))));
        tape.shuffle(&mut shuffled, "shuffled env");
        let one = request_with(env, list([])).expect("blaze-spawn: a drawn env is well formed");
        let other = request_with(shuffled, list([])).expect("blaze-spawn: a drawn env is well formed");
        assert_eq!(one.key(g()), other.key(g()), "a shuffled env gives one key");
        drop(one);
        drop(other);
    });
}

/// Prints `test tests::fixed_env_is_always_there ... ok`. A request made with no environment
/// holds `LANG=C`, `LC_ALL=C`, `SOURCE_DATE_EPOCH=0` and `TZ=UTC0` (READINESS.md 1d); restating
/// one is allowed; `TZ=Europe/Berlin` is refused as `FixedEnv`.
#[test]
fn fixed_env_is_always_there() {
    let request = request_with(list([]), list([])).expect("blaze-spawn: an empty env is well formed");
    let held = request.env.iter().map(|(name, value)| (name.as_str(), value.as_str()));
    assert!(held.eq(fixed_env()), "an empty env holds the four fixed entries, sorted");
    drop(request);
    drop(request_with(list([(s("TZ"), s("UTC0"))]), list([]))
        .expect("restating TZ=UTC0 is allowed"));
    let berlin = request_with(list([(s("TZ"), s("Europe/Berlin"))]), list([])).expect_err("TZ is fixed");
    assert!(matches!(&berlin, RequestError::FixedEnv { name: "TZ" }), "another time zone is refused");
    drop(berlin);
}

/// Prints `test tests::an_unsorted_record_is_refused ... ok`. A record whose writable folders or
/// environment are out of order is refused, naming the field: a record is canonical or refused.
#[test]
fn an_unsorted_record_is_refused() {
    let request = request_with(list([]), list([s("/b"), s("/a")])).expect("blaze-spawn: two folders");
    let canonical = { let alloc = g(); SpawnRequest::decode(encoded_request(&request).as_slice(), alloc) };
    let mut writes_swapped = canonical.expect("the canonical record decodes");
    writes_swapped.writes.swap(0, 1);
    let unsorted = { let alloc = g(); SpawnRequest::decode(encoded_request(&writes_swapped).as_slice(), alloc) }.expect_err("writes order");
    assert_eq!(unsorted, Malformed::Unsorted { field: "writes" });

    drop(writes_swapped);
    let mut env_reversed = request;
    env_reversed.env.reverse();
    let unsorted = { let alloc = g(); SpawnRequest::decode(encoded_request(&env_reversed).as_slice(), alloc) }.expect_err("env order");
    assert_eq!(unsorted, Malformed::Unsorted { field: "env" });
    drop(env_reversed);
}

/// A model executor: replays one recorded answer for any request (rule 78's other strategy).
struct Scripted<'b> {
    answer: &'b [u8],
}

impl Executor for Scripted<'_> {
    fn name(&self) -> &'static str {
        "scripted"
    }

    fn answer(
        &self,
        _request: &SpawnRequest,
        _files: &dyn Files,
        alloc: Alloc<'_>,
    ) -> Result<SpawnAnswer, SpawnRefused> {
        let decoded = SpawnAnswer::decode(self.answer, alloc);
        match decoded {
            Ok(answer) => Ok(answer),
            Err(malformed) => {
                let mut what = GuardedString::from_str("its recorded answer is malformed: ", alloc);
                write!(what, "{malformed}").expect("blaze-spawn tests: writing into a String does not fail");
                Err(SpawnRefused::Refused { program: String::from("scripted"), what: String::from(what.as_str()) })
            }
        }
    }
}

/// The bytes of no file.
struct NoFiles;

impl Files for NoFiles {
    fn bytes(&self, _path: &str) -> Option<&[u8]> {
        None
    }
}

/// Prints `test tests::an_answer_round_trips_and_its_digest_ignores_order ... ok`. An answer made
/// from shuffled lists (and a repeated read-list row) has the digest of the one made in order;
/// it round-trips through its encoding, and through the scripted executor.
#[test]
fn an_answer_round_trips_and_its_digest_ignores_order() {
    check(Config::cases(64), |tape| {
        let written = list((0..tape.int_in(0u32..=4, "written")).map(|n| {
            let bytes = if tape.coin("removed") {
                None
            } else {
                let mut bytes = list(core::iter::repeat_n(0u8, tape.int_in(0usize..=8, "file length")));
                tape.fill(&mut bytes, "file bytes");
                Some(bytes)
            };
            Written { path: named("/w/", n), bytes }
        }));
        let mut seen = list((0..tape.int_in(0u32..=4, "seen")).map(|n| {
            let path = named("/r/", n / 2);
            match tape.index(3, "kind") {
                0 => Seen::Read { path, digest: id(u64::from(n / 2)) },
                1 => Seen::Miss { path },
                _ => Seen::List { path, digest: id(100 + u64::from(n / 2)) },
            }
        }));
        if let Some(row) = seen.first() {
            { 
                let copy = row.with_path(String::from(row.path()));
                seen.push(copy);
            }
        }
        let status = if tape.coin("signal") { Status::Signal(tape.int("signal")) } else { Status::Code(tape.int("code")) };

        let mut written_shuffled = list(written.iter().map(|file| Written {
            path: s(&file.path),
            bytes: file.bytes.as_ref().map(|bytes| { let alloc = g(); bytes.clone() }),
        }));
        tape.shuffle(&mut written_shuffled, "written order");
        let mut seen_shuffled = list(seen.iter().map(|row| {  row.with_path(String::from(row.path())) }));
        tape.shuffle(&mut seen_shuffled, "seen order");
        // Two rows of one path and kind with different digests are refused; the drawn rows can
        // hold such a pair, and then both orders must refuse it alike.
        let ordered = { let alloc = g(); SpawnAnswer::new(status, list(*b"out"), list(*b"err"), written, seen, alloc) };
        let shuffled = { let alloc = g();
            SpawnAnswer::new(status, list(*b"out"), list(*b"err"), written_shuffled, seen_shuffled, alloc)
        };
        let (ordered, shuffled) = match (ordered, shuffled) {
            (Ok(ordered), Ok(shuffled)) => (ordered, shuffled),
            (Err(one), Err(other)) => {
                drop(one);
                drop(other);
                return;
            }
            (one, other) => panic!("one order refused and the other did not: {one:?} / {other:?}"),
        };
        assert_eq!(ordered, shuffled, "the answer does not hold its lists' order");
        assert_eq!(ordered.digest(g()), shuffled.digest(g()), "the digest does not hold its lists' order");

        let bytes = encoded_answer(&ordered);
        assert_eq!(ordered.digest(g()), ContentId::of("blaze v2 spawn answer 1", &bytes));
        let decoded = { let alloc = g(); SpawnAnswer::decode(&bytes, alloc) }.expect("blaze-spawn: a canonical answer decodes");
        assert_eq!(decoded, ordered, "the decoded answer is the answer");
        let encoded = encoded_answer(&decoded);
        assert_eq!(encoded, bytes, "the decoded answer encodes to the same bytes");
        drop(encoded);
        drop(decoded);

        let scripted = Scripted { answer: &bytes };
        let request = base(None);
        let replayed = { let alloc = g(); scripted.answer(&request, &NoFiles, alloc) }.expect("blaze-spawn: the scripted executor answers");
        assert_eq!(replayed.digest(g()), ordered.digest(g()), "the scripted executor gives the recorded answer");
        drop(replayed);
        drop(request);
        drop(bytes);
        drop(ordered);
        drop(shuffled);
    });
}

/// Prints `test tests::off_refuses_naming_the_program ... ok`. With no sandbox, a `perl` spawn is
/// refused by name, saying why (D94), and is never run natively (rule 3).
#[test]
fn off_refuses_naming_the_program() {
    let off = Off { why: NoSandbox::OwnerHasNotAllowed };
    let request = base(None);
    let result = { let alloc = g(); off.answer(&request, &NoFiles, alloc) };
    drop(request);
    let refused = match result {
        Ok(answer) => panic!("blaze-spawn: `Off` answered a spawn: {answer:?}"),
        Err(refused) => refused,
    };
    assert!(
        matches!(&refused, SpawnRefused::NoSandbox { program, why: NoSandbox::OwnerHasNotAllowed } if program.as_str() == "perl"),
        "the refusal is NoSandbox for perl: {refused:?}"
    );
    let mut text = GuardedString::new_in(g());
    write!(text, "{refused}").expect("blaze-spawn tests: writing into a String does not fail");
    assert!(text.as_str().starts_with("perl"), "the refusal names the program first: {text}");
    assert!(text.as_str().contains("D94"), "the refusal says why: {text}");
    drop(refused);
}
