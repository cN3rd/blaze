use super::{ContentId, Key};
use crate::store::{Facts, Home, HomeRoot};
use blaze_cas::plain::{Liveness, Settings};
use blaze_keyed::kind::{Namespace, ReservedTag};

#[test]
fn multi_hop_engine_answer_survives_gc_and_recovers_evicted_payloads() {
    super::reach_shard_tests::radix_65536_page_answer_lazy_read_four_page_edit_and_index_reachability();

    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::BlazeHome(temp.path().to_str().expect("path")))).expect("home");
    let alloc = std::alloc::Global;
    let payload = blaze_cas::Key(ContentId::of("engine GC payload", b"body"));
    let head = blaze_cas::Key(ContentId::of("engine GC head", b"head"));
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 300 },
            Liveness::Reached,
            alloc,
        )
        .expect("open");
    lent.put(&payload, Namespace::LOCAL, ReservedTag::Drive.tag(), b"body").expect("payload");
    lent.put(&head, Namespace::LOCAL, ReservedTag::Drive.tag(), b"head").expect("head");
    lent.index_beside(head, &[head, payload]).expect("head and payload reach");
    let reach = lent.index(&[head, blaze_cas::plain::beside_key(head)]).expect("reach index");
    lent.root_through("engine.answer", &[reach], blaze_cas::plain::ROOT_LIFE_NS)
        .expect("pin answer");
    lent.commit().expect("commit");
    drop(lent);

    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 301 },
            Liveness::Reached,
            alloc,
        )
        .expect("reopen");
    lent.fold_slice().expect("GC");
    lent.commit().expect("publish GC");
    assert!(lent.root_named("engine.answer").is_some());
    assert_eq!(lent.get(&head).expect("read head").expect("kept head").bytes, b"head");
    assert_eq!(lent.get(&payload).expect("read payload").expect("kept payload").bytes, b"body");
}

#[test]
fn current_heads_overlay_survives_collection_of_an_equal_old_record() {
    use crate::store::{CommandStore, Store as _};
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::BlazeHome(temp.path().to_str().expect("path")))).expect("home");
    let settings = Settings::default();
    let key = Key(ContentId::of("current head", b"same bytes"));
    let stored = blaze_cas::Key(key.0);
    let old = home
        .open_store_with_liveness(
            &settings,
            Facts { boot: Some(1), nonce: 320 },
            Liveness::Reached,
            std::alloc::Global,
        )
        .expect("old");
    old.put(&stored, Namespace::LOCAL, ReservedTag::Drive.tag(), b"same bytes").expect("old head");
    old.root_for("old.answer", &[stored], blaze_cas::plain::ROOT_LIFE_NS).expect("old root");
    old.release_lease();
    old.commit().expect("old commit");
    drop(old);

    let heads = home
        .open_store_with_liveness(
            &settings,
            Facts { boot: Some(1), nonce: 321 },
            Liveness::Reached,
            std::alloc::Global,
        )
        .expect("heads");
    heads.release_lease();
    let mut current = CommandStore::new(&heads, false, 0).expect("current heads");
    current.put_head_parts(key, &[b"same bytes"]).expect("stage equal current head");

    let gc = home
        .open_store_with_liveness(
            &settings,
            Facts { boot: Some(1), nonce: 322 },
            Liveness::Reached,
            std::alloc::Global,
        )
        .expect("GC");
    gc.release_lease();
    gc.unroot("old.answer");
    gc.commit().expect("evict old root");
    gc.fold_slice().expect("collect old head");
    gc.commit().expect("publish GC");
    drop(gc);
    heads.commit().expect("publish current heads after GC");
    assert_eq!(
        current.get(key).expect("read current").expect("current head survived").bytes,
        b"same bytes"
    );
}

#[test]
fn unit_graph_stored_answer_survives_jit_gc_and_recovers_missing_start_page() {
    use crate::engine_check::{EngineCheckError, StoredRecovery};
    use blaze_drive::{Kind, Name};
    use blaze_engine::last::LastError;
    use blaze_engine::pages::PagesError;

    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::BlazeHome(temp.path().to_str().expect("path")))).expect("home");
    let alloc = std::alloc::Global;
    let cert = ContentId::of("jit certificate", b"unit graph");
    let cert_key = blaze_cas::Key(cert);
    let page = blaze_cas::Key(ContentId::of("jit start page", b"page"));
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 310 },
            Liveness::Reached,
            alloc,
        )
        .expect("open");
    lent.put(&cert_key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"unit graph").expect("cert");
    lent.put(&page, Namespace::LOCAL, ReservedTag::Drive.tag(), b"start page").expect("page");
    lent.root_for("checkout.answer", &[cert_key], blaze_cas::plain::ROOT_LIFE_NS).expect("answer");
    let index = lent.index(&[page]).expect("page reach");
    lent.root_through("checkout.reach", &[index], blaze_cas::plain::ROOT_LIFE_NS).expect("reach");
    lent.commit().expect("commit source answer");
    crate::engine_check::pin_jit_cert_roots(&lent, Some("checkout"), cert).expect("pin JIT");
    lent.commit().expect("commit JIT roots");
    lent.unroot("checkout.answer");
    lent.unroot("checkout.reach");
    lent.commit().expect("remove checkout roots");
    drop(lent);
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 311 },
            Liveness::Reached,
            alloc,
        )
        .expect("reopen");
    lent.fold_slice().expect("JIT GC");
    lent.commit().expect("publish GC");
    assert!(
        lent.roots().iter().any(|(name, _)| name.starts_with("jit.") && name.ends_with(".reach"))
    );
    assert_eq!(
        lent.get(&page).expect("page read").expect("JIT page survived").bytes,
        b"start page"
    );
    let name = Name::new(Kind::UnitGraph, ContentId::of("missing unit graph", b"graph"));
    let missing = Key(ContentId::of("missing page", b"page"));
    let error = crate::CliError::EngineCheck(EngineCheckError::StartPage {
        name,
        why: LastError::Pages(PagesError::Missing { page: 0, key: missing }),
    });
    let pointer = Key(ContentId::of("prior answer pointer", b"pointer"));
    let first = StoredRecovery::Normal
        .after_missing(&error, Some((pointer, false)), true)
        .expect("recover own answer");
    assert_eq!(first.0, StoredRecovery::SkipOwn { exclude: pointer });
    let second = first.0.after_missing(&error, None, true).expect("rebuild from no stored answer");
    assert_eq!(second.0, StoredRecovery::Fresh);
}
