//! Restart from persisted bytes, using the same encoder, block lookup and writer as the
//! command. The oracle is the semantic printer over the current text, plus independent
//! expectations for the moved line, the fix command, the grouped heads and the tally.

use super::{
    Class, CliError, ContentId, Key, Kind, Lines, Name, RenderWrite, Rendered, Rendering, Sources,
    Tail, ViewSlot, decode, print, print_all,
};
use blaze_report::frame::Caps;
use blaze_report::frame::plain::View;
use blaze_sim::{Broke, Config, Tape, check};
use std::io::Write as _;
use std::vec::Vec as Bytes;

const FILE: &str = "lib.rs";
const BODY: &str = "fn broken() {}\n";
const MOVED: &str = "// comment above the item\nfn broken() {}\n";
const MANIFEST: &str = "core = \"1\"\n";

fn tools() -> blaze_engine::Tools {
    blaze_engine::Tools([blaze_drive::Tool(ContentId([5; 32])); blaze_drive::key::KINDS])
}

fn shown(view: View, render_storage: &print::RenderStorage) -> print::Shown<'_> {
    let mut shown = print::Shown::new(Caps::LINES, view, "/ws", render_storage);
    shown.output_only = true;
    shown
}

struct Snapshot {
    record: Bytes<u8>,
    lines: Key,
    semantic: Key,
    presentation: ContentId,
    expected: Bytes<u8>,
    trailer: Bytes<u8>,
    publication: Bytes<Op>,
}

#[derive(Clone)]
enum Op {
    Put(Key, Bytes<u8>),
    Pin(Key),
}

#[derive(Default, Clone)]
struct Store {
    records: std::collections::BTreeMap<Key, Bytes<u8>>,
    root: Option<Key>,
}

impl Store {
    fn apply(&mut self, op: &Op) {
        match op {
            Op::Put(key, bytes) => {
                if let Some(previous) = self.records.insert(*key, bytes.clone()) {
                    assert_eq!(previous, *bytes, "a content key always names the same bytes");
                }
            }
            Op::Pin(key) => self.root = Some(*key),
        }
    }

    fn reopen(&self) -> Result<Rendered<'_>, Broke> {
        let key = self
            .root
            .ok_or_else(|| Broke::Oracle("lost the previously committed render root".into()))?;
        let bytes = self
            .records
            .get(&key)
            .ok_or_else(|| Broke::Oracle("render pin survived without its bytes".into()))?;
        Rendered::open(bytes).map_err(|why| Broke::Oracle(why.to_string()))
    }
}

fn snapshot(moved: bool, view: View, previous: Option<&Snapshot>) -> Snapshot {
    let world = tempfile::Builder::new()
        .prefix("blaze-render-replay-")
        .tempdir_in(".")
        .expect("test directory");
    let root = world.path();
    let mut out = std::sync::Mutex::new(Bytes::new());
    let source = if moved { MOVED } else { BODY };
    let mut rows = crate::sweep::Rows::new();
    for (kind, path, text) in [
        (crate::sweep::LeafKind::Slot, FILE, source),
        (crate::sweep::LeafKind::Manifest, "Cargo.toml", MANIFEST),
    ] {
        std::fs::write(root.join(path), text).expect("fixture file");
        rows.push(kind, 0, path, None, ContentId::of(crate::sweep::FILE_DOMAIN, text.as_bytes()));
    }
    let sources = Sources::default();
    let mut lines = Lines::builder_in();
    let edition = crate::fix::ITEM_GRAMMAR;
    let (_, _, chain) = crate::fix::item_of(BODY, 3, Some(edition));
    lines.placed(
        Name::file(FILE.as_bytes()),
        crate::work::SYNTAX,
        3,
        9,
        FILE.as_bytes(),
        chain,
        edition,
        b"expected an expression",
    );
    let manifest = Name::file(b"Cargo.toml");
    lines.finding(
        manifest,
        crate::unused_deps::UNUSED_DEPENDENCY,
        0,
        4,
        Some(b"Cargo.toml"),
        b"core\x1fdependencies\x1fexample",
    );
    lines.note(manifest, Class::Borrows, b"cannot check this borrow");
    for (i, head) in ["a::one", "a::two", "a::one"].into_iter().enumerate() {
        let name = Name::new(
            Kind::Signature,
            ContentId([u8::try_from(i).expect("fixture id fits u8"); 32]),
        );
        lines.note(
            name,
            Class::Head,
            crate::engine_head_notes::seed_words(head, "missing type").as_bytes(),
        );
    }
    let Ok(lines) = lines.validated() else { panic!("invalid diagnostic fixture") };
    let render_storage = print::RenderStorage::default();
    let mut fresh = shown(view, &render_storage);
    let tally = print_all(root, lines.blocks(), &mut fresh, &out).unwrap();
    crate::engine_head_notes::print_grouped(lines.blocks(), &fresh, &out).unwrap();
    let expected = out.lock().expect("output lock").clone();
    let said = core::str::from_utf8(&expected).unwrap();
    let row = if moved { 2 } else { 1 };
    match view {
        View::Json => assert!(
            said.contains(&format!("\"path\":\"lib.rs\",\"line\":{row},\"col\":4")),
            "{said}"
        ),
        View::Agent => assert!(said.contains(&format!("lib.rs:{row}:4")), "{said}"),
        View::Person => unreachable!("the history uses the two deterministic plain views"),
    }
    assert!(
        said.contains("heads: 2 head(s) failed: missing type: first `a::one`, `a::two`"),
        "{said}"
    );
    assert_eq!((tally.heads, tally.borrows, fresh.counts.errors, fresh.fixes.len()), (3, 1, 2, 1));
    let coverage = blaze_report::frame::Coverage { ran: &["types"], not: &["borrows"] };
    print::stage_notes(coverage.not, &fresh, &out).unwrap();
    print::closing(
        &fresh,
        2,
        77,
        Some(3),
        None,
        Some(coverage),
        out.get_mut().expect("output lock"),
    )
    .unwrap();
    let trailer = out.lock().expect("output lock")[expected.len()..].to_vec();
    assert!(
        core::str::from_utf8(&trailer)
            .unwrap()
            .contains(&format!("blaze check --fix {}", fresh.fixes[0]))
    );

    let slot = ViewSlot {
        name: String::new(),
        tools: tools(),
        previous: previous.map(|snapshot| Rendered::open(&snapshot.record).unwrap()),
    };
    let render_storage = print::RenderStorage::default();
    let mut actual = shown(view, &render_storage);
    let (actual_tally, pending) = slot.draw(root, lines.blocks(), &sources, &mut actual).unwrap();
    assert_eq!(actual_tally.listed, tally.listed);
    if let Some(old) = previous {
        let Rendering::Published { blocks, reused, .. } = actual_tally.rendering else {
            panic!("draw produces a new rendering")
        };
        if old.presentation == actual.presentation(&tools()) {
            assert!(
                reused > 0 && reused < blocks,
                "the manifest and head group stand while the moved finding is redrawn"
            );
        } else {
            assert_eq!(reused, 0, "a changed view renders every block for that view");
        }
    }
    sources.cover(&mut rows).unwrap();
    let (binding, encoded) = lines.record_for(pending.placement);
    let storage = crate::engine_lines::LineStorage::new();
    let last = decode(&encoded, &storage).unwrap();
    assert!(
        last.blocks().eq(lines.blocks()),
        "the semantic blocks survive independently of the view"
    );
    let mut publication = Bytes::new();
    pending
        .deliver(
            binding,
            |bytes| out.lock().expect("output lock").write_all(bytes).map_err(CliError::Out),
            |effect| {
                match effect {
                    RenderWrite::Put(key, parts) => publication.push(Op::Put(key, parts.concat())),
                    RenderWrite::Pin(key) => publication.push(Op::Pin(key)),
                }
                Ok(())
            },
        )
        .unwrap();
    let mut store = Store::default();
    for op in &publication {
        store.apply(op);
    }
    let record =
        store.records.remove(&store.root.expect("committed root")).expect("the pinned bytes");
    assert_eq!(
        Rendered::open(&record).unwrap().stream,
        expected.as_slice(),
        "edit rendering equals the fresh printer"
    );
    Snapshot {
        record,
        lines: binding.key,
        semantic: lines.record().0,
        presentation: actual.presentation(&tools()),
        expected,
        trailer,
        publication,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plant {
    Rule,
    OldView,
    OldPlacement,
    LoseSuffix,
}

struct ShortWriter {
    bytes: Bytes<u8>,
    limit: usize,
}

impl std::io::Write for ShortWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let len = self.limit.min(bytes.len());
        self.bytes.extend_from_slice(&bytes[..len]);
        Ok(len)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn history(tape: &Tape, plant: Plant) -> Result<(), Broke> {
    let view = if tape.coin("first view") { View::Agent } else { View::Json };
    let other = if view == View::Json { View::Agent } else { View::Json };
    let first = snapshot(false, view, None);
    let edited = snapshot(true, view, Some(&first));
    let switched = snapshot(false, other, Some(&first));
    assert_eq!(
        first.semantic, edited.semantic,
        "a comment leaves the item-relative finding intact"
    );
    assert_ne!(first.lines, edited.lines, "the placement witness moved");
    assert_eq!(first.lines, switched.lines, "semantic keys are independent of the presentation");

    // Two writers of the SAME view. The plain store may commit a prefix of puts
    // before the final root flip. Fail a sync or crash after any effect, and reopen
    // using either reader's already-acquired answer pointer.
    let mut committed = Store::default();
    for op in &first.publication {
        committed.apply(op);
    }
    let mut staged = committed.clone();
    let mut writers = [edited.publication.iter().peekable(), first.publication.iter().peekable()];
    while writers.iter_mut().any(|w| w.peek().is_some()) {
        let preferred = tape.index(2, "next writer");
        let at = if writers[preferred].peek().is_some() { preferred } else { 1 - preferred };
        staged.apply(writers[at].next().unwrap());
        if tape.coin("commit prefix") {
            committed = staged.clone();
        }
        if tape.coin("failed sync and restart") {
            staged = committed.clone();
            // A process whose transaction was lost cannot issue the remaining pin.
            break;
        }
        let stored = committed.reopen()?;
        for request in [&first, &edited] {
            if stored.matches(request.lines, request.presentation)
                && stored.stream != request.expected
            {
                return Err(Broke::Oracle("a cut published a different answer's bytes".into()));
            }
        }
    }
    let _ = staged.reopen()?;

    let stored = Rendered::open(&first.record).unwrap();
    for (request, label) in
        [(&switched, "incompatible presentation"), (&edited, "stale line placement")]
    {
        let presentation =
            if plant == Plant::OldView { first.presentation } else { request.presentation };
        let lines = if plant == Plant::OldPlacement { first.lines } else { request.lines };
        if stored.matches(lines, presentation) && stored.stream != request.expected {
            return Err(Broke::Oracle(label.into()));
        }
    }
    let render_storage = print::RenderStorage::default();
    let mut restored = shown(view, &render_storage);
    let mut writer =
        ShortWriter { bytes: Bytes::new(), limit: 1 + tape.index(13, "accepted prefix") };
    let mut bulk_calls = 0;
    let tally = stored
        .replay(&mut restored, |bytes| {
            bulk_calls += 1;
            if plant == Plant::LoseSuffix {
                let _accepted = writer.write(bytes).unwrap();
            } else {
                writer.write_all(bytes).unwrap();
            }
            Ok(())
        })
        .unwrap();
    if writer.bytes != first.expected {
        return Err(Broke::Oracle("partial write lost the suffix".into()));
    }
    assert_eq!(bulk_calls, 1);
    assert_eq!(
        (tally.heads, tally.borrows, restored.borrows_unchecked, restored.counts.errors),
        (3, 1, 1, 2)
    );
    let mut out = std::sync::Mutex::new(Bytes::new());
    let coverage = blaze_report::frame::Coverage { ran: &["types"], not: &["borrows"] };
    print::stage_notes(coverage.not, &restored, &out).unwrap();
    print::closing(
        &restored,
        2,
        99,
        Some(0),
        None,
        Some(coverage),
        out.get_mut().expect("output lock"),
    )
    .unwrap();
    assert_eq!(
        *out.lock().expect("output lock"),
        first.trailer,
        "plain closing preserves counts and fix ids after restart"
    );
    Ok(())
}

#[test]
fn restarted_render_equals_fresh_after_edits_and_short_writes() {
    check(Config::cases(16), |tape| history(tape, Plant::Rule));
}

#[test]
fn incompatible_presentation_is_caught() {
    {
        let config = Config::cases(4);
        let run = history;
        let expected = "incompatible presentation";
        blaze_sim::check_given(config.clone(), blaze_sim::Given::NOTHING, |tape| {
            run(tape, Plant::Rule)
        })
        .expect("the clean run must pass");
        let verdict = blaze_sim::search(config, |tape| match run(tape, Plant::OldView) {
            Err(blaze_sim::Broke::Oracle(why)) if !why.contains(expected) => Ok(()),
            result => result,
        });
        assert!(
            matches!(&verdict, blaze_sim::Verdict::Failed(failed)
            if failed.failure.origin == blaze_sim::Origin::Oracle
                && failed.failure.text.contains(expected)),
            "expected {expected:?}: {verdict:?}"
        );
    };
}

#[test]
fn stale_line_placement_is_caught() {
    {
        let config = Config::cases(4);
        let run = history;
        let expected = "stale line placement";
        blaze_sim::check_given(config.clone(), blaze_sim::Given::NOTHING, |tape| {
            run(tape, Plant::Rule)
        })
        .expect("the clean run must pass");
        let verdict = blaze_sim::search(config, |tape| match run(tape, Plant::OldPlacement) {
            Err(blaze_sim::Broke::Oracle(why)) if !why.contains(expected) => Ok(()),
            result => result,
        });
        assert!(
            matches!(&verdict, blaze_sim::Verdict::Failed(failed)
            if failed.failure.origin == blaze_sim::Origin::Oracle
                && failed.failure.text.contains(expected)),
            "expected {expected:?}: {verdict:?}"
        );
    };
}

#[test]
fn dropped_partial_write_is_caught() {
    {
        let config = Config::cases(4);
        let run = history;
        let expected = "partial write lost the suffix";
        blaze_sim::check_given(config.clone(), blaze_sim::Given::NOTHING, |tape| {
            run(tape, Plant::Rule)
        })
        .expect("the clean run must pass");
        let verdict = blaze_sim::search(config, |tape| match run(tape, Plant::LoseSuffix) {
            Err(blaze_sim::Broke::Oracle(why)) if !why.contains(expected) => Ok(()),
            result => result,
        });
        assert!(
            matches!(&verdict, blaze_sim::Verdict::Failed(failed)
            if failed.failure.origin == blaze_sim::Origin::Oracle
                && failed.failure.text.contains(expected)),
            "expected {expected:?}: {verdict:?}"
        );
    };
}

#[test]
fn certified_stdout_needs_no_source_and_fixes_keep_the_listing_path() {
    let saved = snapshot(false, View::Agent, None);
    // A new world, with neither source file. A reopen or a re-placement cannot succeed.
    let mut bytes = Bytes::new();
    let out = std::sync::Mutex::new(&mut bytes as &mut (dyn std::io::Write + Send));
    let slot = ViewSlot {
        name: String::new(),
        tools: tools(),
        previous: Some(Rendered::open(&saved.record).unwrap()),
    };
    let render_storage = print::RenderStorage::default();
    let mut request = shown(View::Agent, &render_storage);
    request.quiet = true;
    assert!(slot.certified(saved.lines, &mut request, &out).unwrap().is_none());
    request.quiet = false;
    request.each = true;
    assert!(slot.certified(saved.lines, &mut request, &out).unwrap().is_none());
    request.each = false;
    request.output_only = false;
    assert!(slot.certified(saved.lines, &mut request, &out).unwrap().is_none());
    let render_storage = crate::print::RenderStorage::default();
    let mut relocated = print::Shown::new(Caps::LINES, View::Agent, "/other", &render_storage);
    relocated.output_only = true;
    assert_eq!(
        relocated.presentation(&tools()),
        request.presentation(&tools()),
        "an agent view carries no absolute link"
    );
    let links = Caps { form: blaze_report::frame::Form::Frames, hyperlinks: true, ..Caps::LINES };
    let render_storage = crate::print::RenderStorage::default();
    let one = print::Shown::new(links, View::Person, "/ws", &render_storage);
    let render_storage = crate::print::RenderStorage::default();
    let two = print::Shown::new(links, View::Person, "/other", &render_storage);
    assert_ne!(
        one.presentation(&tools()),
        two.presentation(&tools()),
        "clickable headers embed the checkout"
    );
    drop(out);
    assert!(bytes.is_empty(), "a miss transfers nothing");
    let out = std::sync::Mutex::new(&mut bytes as &mut (dyn std::io::Write + Send));
    request.output_only = true;
    let tally = slot.certified(saved.lines, &mut request, &out).unwrap().unwrap();
    drop(out);
    assert_eq!(bytes, saved.expected);
    assert_eq!((tally.listed, tally.heads, tally.borrows, request.counts.errors), (2, 3, 1, 2));
    assert_eq!(tally.tail, Tail::default());

    let render_storage = print::RenderStorage::default();
    let mut failed = shown(View::Agent, &render_storage);
    let mut stopped = ShortWriter { bytes: Bytes::new(), limit: 1 };
    let error = slot
        .previous
        .unwrap()
        .replay(&mut failed, |bytes| {
            let prefix = stopped.write(bytes).unwrap();
            stopped.limit = 0;
            stopped.write_all(&bytes[prefix..]).map_err(CliError::Out)
        })
        .unwrap_err();
    match error {
        CliError::Out(_) => {}
        other => panic!("a short write stops the replay as an output error, not {other:?}"),
    }
    assert_eq!(stopped.bytes, saved.expected[..1]);
    assert!(
        failed.ready_to_replay(),
        "a failed transfer must not install a successful printing tally"
    );
}

#[test]
fn placement_reads_belong_to_the_certificate() {
    use crate::sweep::{AT_MOD_RS, LeafKind, MODULE, Rows};
    let sources = Sources::default();
    let id = ContentId::of(crate::sweep::FILE_DOMAIN, BODY.as_bytes());
    sources.observe("m/mod.rs", BODY.as_bytes()).unwrap();
    let mut rows = Rows::new();
    rows.push(LeafKind::Slot, MODULE | AT_MOD_RS, "m.rs", None, id);
    sources.cover(&mut rows).unwrap();
    assert_eq!(rows.rows.len(), 1, "the module slot witnesses its physical path");
    sources.observe("included.rs", BODY.as_bytes()).unwrap();
    sources.cover(&mut rows).unwrap();
    let added = rows.rows.last().unwrap();
    assert_eq!(
        (rows.path(added), added.kind, added.flags, added.id),
        ("included.rs", LeafKind::Slot, 0, id)
    );
    match sources.observe("included.rs", MOVED.as_bytes()) {
        Err(CliError::Draw(print::DrawError::Changed { .. })) => {}
        other => panic!("a file placed twice with other bytes: {other:?}"),
    }
    rows.push(
        LeafKind::Slot,
        0,
        "included.rs",
        None,
        ContentId::of(crate::sweep::FILE_DOMAIN, MOVED.as_bytes()),
    );
    match sources.cover(&mut rows) {
        Err(CliError::Draw(print::DrawError::Changed { .. })) => {}
        other => panic!("a covered row whose file moved: {other:?}"),
    }
}

#[test]
fn a_new_view_is_pinned_and_read_after_reopening_the_store() {
    use crate::store::Store as _;
    let world =
        tempfile::Builder::new().prefix("blaze-new-view-").tempdir_in(".").expect("test directory");
    let root = world.path().join("ws");
    let home = world.path().join("h");
    std::fs::create_dir_all(&root).expect("checkout");
    std::fs::create_dir_all(&home).expect("home");
    let mut stdout = Bytes::new();
    let mut lines_key = None;
    let mut expected = Bytes::new();
    for (pass, view) in
        [View::Agent, View::Agent, View::Json, View::Json, View::Person, View::Person]
            .into_iter()
            .enumerate()
    {
        let mut chunk = Bytes::new();
        let out = std::sync::Mutex::new(&mut chunk as &mut (dyn std::io::Write + Send));
        let mut err = Bytes::new();
        let opened = crate::store::open_for_command(
            Some(crate::store::HomeRoot::UserHome(home.to_str().expect("UTF-8 home"))),
            None,
            &root,
            "ws",
            &mut err,
        )
        .unwrap();
        let mut store =
            crate::store::CommandStore::new(&opened.lent, false, opened.open_ns).unwrap();
        let render_storage = print::RenderStorage::default();
        let mut request = shown(view, &render_storage);
        let slot = ViewSlot::load(&opened.lent, "engine.replay.fixture", false, &request, &tools())
            .unwrap();
        let tally = if let Some(key) = lines_key {
            if pass == 2 || pass == 4 {
                assert!(slot.certified(key, &mut request, &out).unwrap().is_none());
                slot.standing(&root, &mut store, key, &mut request, &out).unwrap().unwrap()
            } else {
                slot.certified(key, &mut request, &out)
                    .unwrap()
                    .expect("the previous process published this view")
            }
        } else {
            let mut lines = Lines::builder_in();
            lines.note(Name::file(b"lib.rs"), Class::Unchecked, b"not checked");
            let mut rows = crate::sweep::Rows::new();
            let (tally, (key, bytes)) =
                slot.render(&root, &mut store, &lines, &mut rows, &mut request, &out).unwrap();
            store.put(key, &bytes).unwrap();
            store.pin("engine.replay.fixture.semantic", &[key]).unwrap();
            lines_key = Some(key);
            tally
        };
        assert_eq!(tally.unchecked, 1);
        expected.extend_from_slice(if view == View::Json {
            b"{\"note\":\"not checked\"}\n"
        } else {
            b"note: not checked\n"
        });
        drop(out);
        stdout.extend_from_slice(&chunk);
        assert_eq!(stdout, expected);
        if view == View::Person {
            let (nanos, entered) = if pass == 4 { (1_100_000, 5) } else { (500_000, 0) };
            let emitted = chunk.len();
            print::closing(&request, 1, nanos, Some(entered), None, None, &mut chunk).unwrap();
            stdout.extend_from_slice(&chunk[emitted..]);
            let bytes = stdout.clone();
            let closing = core::str::from_utf8(&bytes[expected.len()..]).unwrap();
            assert!(closing.contains(if pass == 4 { "1.1 ms" } else { "0.5 ms" }), "{closing}");
            assert!(
                closing.contains(if pass == 4 { "5 rebuilt" } else { "nothing changed" }),
                "{closing}"
            );
            expected = bytes;
        }
        store.after_answer(&mut blaze_drive::profile::Profile::default()).unwrap();
        drop(store);
        crate::store::after_answer_printed(opened.lent, &opened.home, false, &mut err).unwrap();
    }
}
