//! Assemble a standalone boot image from all or hot-only JIT records.

use blaze_cas::plain::Par as _;
use blaze_code::record::{Space, Symbol};
use blaze_ladder::body_ids::RowKind;
use blaze_ladder::code_records::{
    Builder, CodeKey, CodeStore, EntryError, EntryView, entry_under, statics,
};
use blaze_ladder::native_links::Platform;
use blaze_ladder::run::make_one::NamesRecords;
use blaze_ladder::run::special::{EntryForm, Roots, Special, make_special};
use blaze_launch::bundle_archive::{NativeArtifactInput, NativeArtifactKind};
use blaze_launch::wire::run::Symbol as ExportWord;
use std::vec::Vec;
use foldhash::fast::FixedState;
use hashbrown::HashSet as Set;

use crate::CliError;
use crate::boot_image::{
    DatumInput, Geometry, GroupInput, ImageView, NONE_U32, SlotEntry, build_image_par,
};
use crate::engine_native::{NativeAsk, NativeLoadMode, NativeSend};
use crate::graph::TargetTriple;
use crate::store::CxPar;
use blaze_cli_store_ops::code_store::HomeCodeStore;

use super::error::{ExportCliError, box_err};
use super::walk::WalkState;
use super::walk_cache::RowOutcome;

pub(super) const TLS_SPECIALS: [Special<'static>; 2] = [Special::Getter, Special::Ender];

fn refused(why: std::fmt::Arguments<'_>) -> CliError {
    CliError::Export(Box::new(ExportCliError::JitLauncher {
        shown: super::error::ErrorText(format!("JIT bundle: {why}")),
    }))
}

fn read_entry<'a>(
    store: &'a dyn blaze_ladder::code_records::CodeStore,
    key: CodeKey,
    symbol: Symbol,
    heap: std::alloc::Global,
) -> Result<(CodeKey, &'a [u8]), CliError> {
    entry_under(store, key)
        .map_err(|why| {
            refused(
                format_args!("reading {}: {}", const_hex::display(&symbol.0), &why),
            )
        })?
        .ok_or_else(|| box_err(ExportCliError::MissingEntry { symbol: symbol.0 }, heap))
}

/// Deterministic, host-path-free embedded archive filename for a `BNL2` native library.
fn native_archive_name(hex: &str, platform: Platform) -> String {
    let ext = match platform {
        Platform::MacosArm64 => ".dylib",
        Platform::LinuxArm64 | Platform::LinuxX86_64 => ".so",
    };
    format!("lib{hex}{ext}")
}

fn validate_bundle_slots(
    mut slots: impl Iterator<Item = SlotEntry>,
) -> Result<(), [u8; 32]> {
    slots.find(|slot| slot.code_off == NONE_U32).map_or(Ok(()), |slot| Err(slot.symbol))
}

/// Scan the image once, preserving descriptor order for missing-word errors.
fn validate_native_exports(
    slots: impl Iterator<Item = SlotEntry>,
    words: &[ExportWord],
    alloc: std::alloc::Global,
) -> Result<(), [u8; 32]> {
    if words.is_empty() {
        return Ok(());
    }
    let mut missing = Set::with_capacity_and_hasher_in(words.len(), FixedState::default(), alloc);
    for word in words {
        missing.insert(word.0);
    }
    for slot in slots {
        if slot.code_off != NONE_U32 && missing.remove(&slot.symbol) && missing.is_empty() {
            return Ok(());
        }
    }
    for word in words {
        if missing.contains(&word.0) {
            return Err(word.0);
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct BundleRecord<'a> {
    symbol: Symbol,
    proof: blaze_tier::record::VerifiedRecordBytes<'a>,
    id: [u8; 32],
    // None means the caller must resolve position slots with its NamesRecords.
    publication: Option<Result<bool, blaze_code::unwind::UnwindError>>,
}

impl<'a> BundleRecord<'a> {
    fn new(symbol: Symbol, entry: &EntryView<'a>, no_personality: bool) -> Self {
        let view = &entry.record;
        let bytes = view.bytes();
        // Position-free record_publication needs only the checked unwind rows.
        // Keep errors until publication so earlier stages still take precedence.
        let publication = if view.position_slots() != 0 {
            None
        } else if no_personality {
            Some(view.unwind().map(|rows| rows.lands()))
        } else {
            Some(Ok(false))
        };
        Self {
            symbol,
            proof: view.verified_bytes(),
            id: *blake3::hash(bytes).as_bytes(),
            publication,
        }
    }
}

fn datum_input<'a>(symbol: Symbol, datum: &blaze_code::datum::DatumView<'a>) -> DatumInput<'a> {
    DatumInput { symbol: symbol.0, bytes: datum.encoded() }
}

#[expect(
    clippy::too_many_arguments,
    reason = "assembles a BZEX01 boot image plus optional embedded BNL2 native library into BZBA01"
)]
pub(super) fn boot_image<D: blaze_core::Driver>(
    native_ask: &NativeAsk<'_>,
    target: TargetTriple,
    native_send: Option<NativeSend<'_>>,
    state: &WalkState<'_, '_, D>,
    roots: &Roots,
    builder: &Builder,
    names: NamesRecords<'_>,
    heap: std::alloc::Global,
    // bundle_archive::encode writes directly into the publication buffer.
    out: &mut Vec<u8>,
) -> Result<(), CliError> {
    if roots.form == EntryForm::Comptime {
        return Err(CliError::Usage("--bundle cannot launch a comptime entry"));
    }
    let _link_phase = crate::code_pool::enter_active_phase(
        crate::code_pool::BuildPhase::Link,
        std::thread::available_parallelism().map_or(1, |workers| workers.get() as u32),
        "bundle::boot_image",
    );
    let alloc = std::alloc::Global;
    let shared = std::alloc::Global;
    let par = CxPar::new();
    // Only the command thread touches the walk and the store's RefCell-backed
    // index. Workers receive only borrowed entry bytes and plain row metadata.
    let mut entries = Vec::with_capacity(state.outcomes.len());
    // Decode the collected prefix before reporting a later read or walk error.
    let mut walk_error = None;
    for (row, outcome) in state.outcomes.iter().enumerate() {
        let symbol = state.walk.symbol(row);
        let kind = state.walk.kind(row);
        let (entry, proof) = match outcome {
            RowOutcome::Keyed(key) => match read_entry(&state.codes, *key, symbol, heap) {
                Ok((under, bytes)) => (bytes, state.codes.pinned_record(under, bytes)),
                Err(why) => {
                    walk_error = Some(why);
                    break;
                }
            },
            RowOutcome::Unkeyed(bytes) => (bytes.as_slice(), None),
            RowOutcome::LirStub { .. }
            | RowOutcome::LirStubKeyed(_)
            | RowOutcome::Lto { .. }
            | RowOutcome::LtoCached(_)
            | RowOutcome::UnbuiltStub(_)
            | RowOutcome::DeadStripped
            | RowOutcome::Failed => {
                walk_error = Some(refused(
                    format_args!("no executable record for {}", const_hex::display(&symbol.0)),
                ));
                break;
            }
        };
        entries.push((symbol, kind, entry, proof));
    }
    let tls_descriptor = blaze_ladder::symbols::tls_desc_symbol();
    let getter = blaze_ladder::symbols::tls_getter_symbol();
    let head = roots.head();
    let no_personality = head.personality.is_none();
    let rows = entries.as_slice();
    let decoded = par.map_range(rows.len(), 64, alloc, |lo, hi| {
        let mut records = Vec::with_capacity(hi - lo);
        let mut datums = Vec::new();
        let mut has_tls = false;
        for &(symbol, kind, bytes, proof) in rows.iter().skip(lo).take(hi - lo) {
            // One checked entry view supplies both the record and its vtables.
            let malformed = |why| (symbol, why);
            match kind {
                RowKind::Instance => {
                    let entry = EntryView::read_pinned(bytes, proof).map_err(malformed)?;
                    let view = &entry.record;
                    has_tls |= (0..view.targets()).any(|i| {
                        let reference = view.target(i);
                        reference.space == Space::Tls
                            || reference.symbol == tls_descriptor
                            || reference.symbol == getter
                    });
                    records.push(BundleRecord::new(symbol, &entry, no_personality));
                    entry.each_vtable(
                        |s, d| {
                            datums.push(datum_input(s, &d));
                            Ok(())
                        },
                        malformed,
                    )?;
                }
                RowKind::Static | RowKind::ThreadLocal => {
                    let entry = statics::StaticEntryView::read(bytes).map_err(malformed)?;
                    has_tls |= kind == RowKind::ThreadLocal;
                    datums.push(datum_input(symbol, &entry.datum));
                    entry.each_vtable(
                        |s, d| {
                            datums.push(datum_input(s, &d));
                            Ok(())
                        },
                        malformed,
                    )?;
                }
            }
        }
        Ok::<_, (Symbol, EntryError)>((records, datums, has_tls))
    });
    let mut records = Vec::with_capacity(entries.len());
    drop(entries);
    let mut datums = Vec::new();
    let mut has_tls = false;
    for chunk in decoded {
        let (code, data, tls) = match chunk {
            Ok(decoded) => decoded,
            Err((symbol, why)) => {
                if let Some(later) = walk_error {
                    drop(later);
                }
                let failure = refused(
                    format_args!("decoding {}: {}", const_hex::display(&symbol.0), &why),
                );
                drop(why);
                return Err(failure);
            }
        };
        records.extend_from_slice(code.as_slice());
        datums.extend_from_slice(data.as_slice());
        has_tls |= tls;
    }
    if let Some(why) = walk_error {
        return Err(why);
    }
    let mut special_store = HomeCodeStore::new(state.lent);
    let mut specials = Vec::new();
    if let Some(shim) = roots.shim() {
        specials.push(Special::Shim(shim));
    }
    if has_tls {
        specials.extend_from_slice(&TLS_SPECIALS);
    }
    let mut made = Vec::new();
    for special in specials {
        let name = special.name();
        made.push(make_special(special, builder, &mut special_store, alloc).map_err(|why| {
            refused(
                format_args!("generating {}: {:?}", name, &why),
            )
        })?);
    }
    for special in made {
        let (under, entry) = read_entry(&special_store, special.key, special.symbol, heap)?;
        let view = special_store.read_entry(under, entry).map_err(|why| {
            refused(
                format_args!("decoding generated {}: {}", const_hex::display(&special.symbol.0), &why),
            )
        })?;
        records.push(BundleRecord::new(special.symbol, &view, no_personality));
    }

    let mut values = Vec::with_capacity(records.len());
    for record in records.iter() {
        let symbol = record.symbol;
        let mut row = { std::vec::Vec::new() };
        let needs_personality = match record.publication {
            Some(result) => result
                .map_err(|why| crate::run_parent::ParentError::Unwind { symbol: symbol.0, why }),
            None => crate::run_parent::verified_publication(
                symbol.0,
                record.proof,
                no_personality,
                &mut row,
                || Ok(names),
                alloc,
            ),
        }
        .map_err(|why| box_err(ExportCliError::BundleRecord { symbol: symbol.0, why }, heap))?;
        if needs_personality {
            return Err(refused(
                format_args!("{} requires a panic personality", const_hex::display(&symbol.0)),
            ));
        }
        values.push(row);
    }
    let mut groups = Vec::with_capacity(records.len());
    for (record, row_values) in records.iter().zip(values.iter()) {
        groups.push(GroupInput {
            symbol: record.symbol.0,
            record_id: record.id,
            code_bytes: record.proof.bytes(),
            proof: Some(record.proof),
            values: row_values.as_slice(),
            // Datums belong to the image as a whole. Supply their table once.
            datums: if groups.is_empty() { datums.as_slice() } else { &[] },
            names_tls_desc: has_tls,
            slot_flags: 0,
        });
    }
    let image_error = |why| box_err(ExportCliError::BundleImage(why), heap);
    let geometry = Geometry::for_host().map_err(image_error)?;
    let mut boot_bytes = Vec::new();
    build_image_par(head, groups.as_slice(), geometry, false, shared, &mut boot_bytes)
        .map_err(image_error)?;
    crate::boot_image::set_bundle_flags(
        boot_bytes.as_mut_slice(),
        roots.form,
        false,
    )
    .map_err(image_error)?;
    let image = ImageView::read(boot_bytes.as_slice()).map_err(image_error)?;
    let slots = || (0..image.slot_count()).map(|i| image.slot(i));
    validate_bundle_slots(slots()).map_err(|symbol| {
        refused(format_args!("unplaced BZEX01 slot {}", const_hex::display(symbol)))
    })?;

    if let Some(send) = native_send {
        validate_native_exports(slots(), send.words, alloc).map_err(|symbol| {
            refused(
                format_args!("native library export word {} has no placed body in BZEX01", const_hex::display(&symbol)),
            )
        })?;
        let platform = crate::native_image::platform_for(target).ok_or_else(|| {
            refused(
                format_args!("unsupported target for embedded native library: {}", target.as_str()),
            )
        })?;
        let home_root = native_ask.home_root.ok_or_else(|| {
            refused(
                format_args!("BLAZE_HOME and HOME are unset; cannot read native library record"),
            )
        })?;
        let dir = home_root.open_subpath(crate::run_parent::RECORDS).map_err(|why| {
            refused(
                format_args!("opening native records folder: {}", &why),
            )
        })?;
        if send.hex.len() != 64 || !send.hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(CliError::Usage("invalid native record identifier"));
        }
        let native_bytes = std::fs::read(dir.join(send.hex)).map_err(|why| {
            refused(
                format_args!("reading native library {}: {}", send.hex, &why),
            )
        })?;
        let (descriptor, _) =
            blaze_native::descriptor::read(&native_bytes, platform).map_err(|why| {
                refused(
                    format_args!("verifying embedded BNL2 descriptor: {:?}", &why),
                )
            })?;
        if usize::try_from(descriptor.words) != Ok(send.words.len()) {
            return Err(refused(
                format_args!("BNL2 descriptor word count ({}) disagrees with NativeSend words ({})", descriptor.words, send.words.len()),
            ));
        }
        let mut word_syms = Vec::with_capacity(send.words.len());
        for word in send.words {
            word_syms.push(word.0);
        }
        let archive_name = native_archive_name(send.hex, platform);
        let entry = [NativeArtifactInput {
            record_id: send.library.0,
            kind: NativeArtifactKind::Bnl2Dylib,
            eager: send.load_mode == NativeLoadMode::Eager,
            name: archive_name.as_str(),
            target: target.as_str(),
            words: word_syms.as_slice(),
            payload: &native_bytes,
        }];
        blaze_launch::bundle_archive::encode(boot_bytes.as_slice(), &entry, out).map_err(
            |why| {
                refused(
                    format_args!("encoding BZBA01 archive: {}", &why),
                )
            },
        )?;
    } else {
        blaze_launch::bundle_archive::encode(boot_bytes.as_slice(), &[], out).map_err(|why| {
            refused(
                format_args!("encoding BZBA01 archive: {}", &why),
            )
        })?;
    }
    Ok(())
}

pub(super) fn publish(
    output: &str,
    image: &[u8],
    heap: std::alloc::Global,
) -> Result<u64, CliError> {
    let exe = std::env::current_exe().map_err(|why| {
        refused(
            format_args!("finding blaze executable: {}", &why),
        )
    })?;
    let path = exe.with_file_name(crate::own_process::LAUNCHER);
    let launcher = std::fs::read(&path).map_err(|why| {
        refused(
            format_args!("reading {}: {}", &path.display(), &why),
        )
    })?;
    let bundle = {
        let alloc = std::alloc::Global;
        blaze_export::bundle::assemble(launcher.as_slice(), image)
    }
    .map_err(|why| {
        refused(
            format_args!("embedding BZBA01 in {}: {}", &path.display(), &why),
        )
    })?;
    let bundle = bundle;
    super::link::write_executable(output, bundle.as_slice(), heap)?;
    u64::try_from(bundle.len()).map_err(|_| CliError::Usage("JIT bundle length too large"))
}

#[cfg(test)]
mod tests {
    use super::{
        ExportWord, NONE_U32, Platform, SlotEntry, native_archive_name,
        validate_bundle_slots, validate_native_exports,
    };

    fn slot(symbol: [u8; 32], code_off: u32) -> SlotEntry {
        SlotEntry {
            symbol,
            record_id: [0; 32],
            code_off,
            code_len: if code_off == NONE_U32 { 0 } else { 4 },
            relro_off: 0,
            relro_len: 0,
            flags: 0,
        }
    }

    #[test]
    fn bundle_requires_every_slot_placed() {
        let entry = slot([1; 32], 0);
        let a = [2; 32];
        let b = [3; 32];
        let slots = [entry, slot(a, NONE_U32), slot(b, NONE_U32)];
        assert_eq!(validate_bundle_slots(slots.into_iter()), Err(a));
        assert_eq!(validate_bundle_slots([entry].into_iter()), Ok(()));
    }

    #[test]
    fn native_exports_require_placed_bodies_in_descriptor_order() {
        let alloc = std::alloc::Global;
        let slots = [slot([1; 32], 0), slot([2; 32], NONE_U32)];
        let placed = ExportWord([1; 32]);
        let skipped = ExportWord([2; 32]);
        let absent = ExportWord([3; 32]);
        let validate =
            |words: &[ExportWord]| validate_native_exports(slots.iter().copied(), words, alloc);
        assert_eq!(validate(&[]), Ok(()));
        assert_eq!(validate(&[placed, placed]), Ok(()));
        assert_eq!(validate(&[placed, absent, skipped]), Err(absent.0));
        assert_eq!(validate(&[skipped, absent]), Err(skipped.0));
    }

    #[test]
    fn native_archive_name_is_deterministic_and_host_path_free() {
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mac = native_archive_name(hex, Platform::MacosArm64);
        let lin_a64 = native_archive_name(hex, Platform::LinuxArm64);
        let lin_x64 = native_archive_name(hex, Platform::LinuxX86_64);
        assert_eq!(
            mac.as_str(),
            "lib0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.dylib"
        );
        assert_eq!(
            lin_a64.as_str(),
            "lib0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.so"
        );
        assert_eq!(
            lin_x64.as_str(),
            "lib0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.so"
        );
        assert!(blaze_launch::bundle_archive::validate_archive_name(mac.as_str()));
        assert!(blaze_launch::bundle_archive::validate_archive_name(lin_a64.as_str()));
        assert!(blaze_launch::bundle_archive::validate_archive_name(lin_x64.as_str()));
    }
}
