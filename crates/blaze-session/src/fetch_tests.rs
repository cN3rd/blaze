use blaze_drive::fetch_task;
use blaze_fetch::plan::Unit;
use std::string::String as OwnString;

use super::{FetchEnv, Lockfile, record_path, run, sources_dir};
use crate::work::Did;

fn archive() -> std::vec::Vec<u8> {
    let mut tar = tar::Builder::new(std::vec::Vec::new());
    for (name, kind, bytes) in [
        ("c-1.0.0", tar::EntryType::Directory, &[][..]),
        (
            "c-1.0.0/Cargo.toml",
            tar::EntryType::Regular,
            &b"[package]\nname = \"c\"\nversion = \"1.0.0\"\n"[..],
        ),
        ("c-1.0.0/src/lib.rs", tar::EntryType::Regular, &b"pub fn a() {}\n"[..]),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(kind);
        header.set_size(bytes.len() as u64);
        header.set_mode(if kind.is_dir() { 0o755 } else { 0o644 });
        header.set_cksum();
        tar.append_data(&mut header, name, bytes).expect("tar entry");
    }
    let bytes = tar.into_inner().expect("tar");
    let mut zip = flate2::write::GzEncoder::new(std::vec::Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut zip, &bytes).expect("gzip");
    zip.finish().expect("archive")
}

fn lock_text(sha256: &[u8; 32]) -> OwnString {
    use core::fmt::Write as _;
    let mut text = OwnString::from(concat!(
        "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"c\",\n]\n\n",
        "[[package]]\nname = \"c\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"",
    ));
    for byte in sha256 {
        write!(text, "{byte:02x}").unwrap();
    }
    text.push_str("\"\n");
    text
}

fn env<'a>(home: &'a str, cargo_home: &'a str, locks: &'a super::FetchStorage) -> FetchEnv<'a> {
    FetchEnv {
        locks,
        checkout: "one",
        served: crate::engine_script_reads::Served::Simulated,
        rustflags: blaze_manifest::rustflags::RustflagsEnv::default(),
        home: Some(home),
        blaze_home: None,
        cargo_home: Some(cargo_home),
        start: None,
        toolchain: blaze_toolchain::PINNED,
        sdk: crate::sdk::NONE_IN_TESTS,
        linux_sysroot: Ok(None),
        linux_sysroot_env: crate::sdk::LinuxSysrootEnv::default(),
        exe_dir: Err(super::ExeDirWhy::NotRead),
        lan_peer: super::LanPeerConfig::DISABLED,
        shelf_mode: blaze_proc_macro::clang_shelf::ShelfMode::Offline,
        target: crate::graph::TargetTriple::host()
            .unwrap_or(crate::graph::TargetTriple::Aarch64AppleDarwin),
        target_given: false,
        target_sysroot_env: None,
    }
}

fn unit_c<'a>(units: &'a [Unit<'a>]) -> &'a Unit<'a> {
    units.iter().find(|unit| matches!(unit, Unit::Crate { name: "c", .. })).expect("registry unit")
}

#[cfg(feature = "fetch")]
#[test]
fn offline_miss_never_starts_the_network_machine() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
    let home = temp.path().join("home");
    let cargo_home = temp.path().join("cargo");
    let locks = super::FetchStorage::default();
    let env = env(home.to_str().unwrap(), cargo_home.to_str().unwrap(), &locks);
    let lock = lock_text(&[42; 32]);
    let mut lockfile = Lockfile::read(lock.as_bytes().to_vec(), &locks).expect("lock");
    let name = fetch_task::name(unit_c(&lockfile.units));
    lockfile.want_ahead(core::iter::once(name), &env);
    assert!(lockfile.net.is_none());
    assert!(matches!(run(&mut lockfile, &env, name).expect("offline fetch"), Did::Hole(..)));
    assert!(lockfile.net.is_none());
}

#[test]
fn a_unit_in_cargos_cache_is_adopted_by_the_locks_pin_and_held() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
    let home = temp.path().join("home");
    let cargo_home = temp.path().join("cargo");
    let cargo_archive =
        cargo_home.join("registry/cache/index.crates.io-1949cf8c6b5b557f/c-1.0.0.crate");
    std::fs::create_dir_all(cargo_archive.parent().unwrap()).expect("cargo cache");
    let bytes = archive();
    let sha256 = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let lock = lock_text(&sha256);
    let locks = super::FetchStorage::default();
    let env = env(home.to_str().unwrap(), cargo_home.to_str().unwrap(), &locks);

    std::fs::write(&cargo_archive, &bytes).expect("archive");
    let mut lockfile = Lockfile::read(lock.as_bytes().to_vec(), &locks).expect("lock");
    let unit = unit_c(&lockfile.units);
    let name = fetch_task::name(unit);
    let path = record_path(&unit.key());
    let did = run(&mut lockfile, &env, name).expect("adoption");
    assert!(
        matches!(did, Did::Done(record) if record.out == name.subject && record.findings.is_empty())
    );
    let root = sources_dir(&env).expect("sources");
    let (want, _) = blaze_fetch::unpack::crate_record(
        "c",
        "1.0.0",
        sha256,
        &bytes,
        &blaze_fetch::fetch::Limits::REAL.unpack,
    )
    .expect("network record");
    assert_eq!(std::fs::read(root.join(&path)).expect("adopted record"), want.as_slice());

    std::fs::remove_file(&cargo_archive).expect("remove cargo archive");
    let mut lockfile = Lockfile::read(lock.as_bytes().to_vec(), &locks).expect("lock");
    assert!(matches!(run(&mut lockfile, &env, name).expect("stored fetch"), Did::Done(_)));

    let bad_home = temp.path().join("other-home");
    std::fs::create_dir_all(cargo_home.join("registry/cache/index.crates.io-1949cf8c6b5b557f"))
        .expect("cache");
    let mut tampered = bytes.clone();
    *tampered.last_mut().expect("gzip trailer") ^= 1;
    std::fs::write(&cargo_archive, tampered).expect("tampered archive");
    let bad_env = self::env(bad_home.to_str().unwrap(), cargo_home.to_str().unwrap(), &locks);
    let mut lockfile = Lockfile::read(lock.as_bytes().to_vec(), &locks).expect("lock");
    let did = run(&mut lockfile, &bad_env, name).expect("tamper");
    assert!(!matches!(did, Did::Done(_)), "tampered archive must not be adopted");
    assert!(!sources_dir(&bad_env).expect("other sources").join(path).exists());
}

#[test]
fn a_tampered_archive_in_cargos_cache_is_refused_and_named() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
    let home = temp.path().join("home");
    let cargo_home = temp.path().join("cargo");
    let cargo_archive =
        cargo_home.join("registry/cache/index.crates.io-1949cf8c6b5b557f/c-1.0.0.crate");
    std::fs::create_dir_all(cargo_archive.parent().unwrap()).expect("cargo cache");
    let mut bytes = archive();
    let sha256 = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    *bytes.last_mut().expect("gzip trailer") ^= 1;
    let got = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    std::fs::write(&cargo_archive, &bytes).expect("tampered archive");
    let locks = super::FetchStorage::default();
    let env = env(home.to_str().unwrap(), cargo_home.to_str().unwrap(), &locks);
    let lock = lock_text(&sha256);
    let mut lockfile = Lockfile::read(lock.as_bytes().to_vec(), &locks).expect("lock");
    let unit = unit_c(&lockfile.units);
    let name = fetch_task::name(unit);
    let path = record_path(&unit.key());
    let did = run(&mut lockfile, &env, name).expect("fetch");
    let words = match did {
        Did::Hole(_, words) | Did::FailedSaying(_, words) => words.to_owned(),
        Did::Done(record) => {
            assert_ne!(record.out, name.subject, "tampered archive must not be adopted");
            std::str::from_utf8(&record.messages).expect("UTF-8").to_owned()
        }
        _ => panic!("tampered archive must be refused"),
    };
    let pin = format!("{:x}", blaze_ids::ContentId(sha256));
    let actual = format!("{:x}", blaze_ids::ContentId(got));
    assert!(words.contains("c 1.0.0") && words.contains("registry/cache"), "{words}");
    assert!(words.contains(pin.as_str()) && words.contains(actual.as_str()), "{words}");
    assert!(!sources_dir(&env).expect("sources").join(path).exists());
}

#[test]
fn a_second_worktree_fetches_and_adopts_nothing() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
    let home = temp.path().join("home");
    let cargo_home = temp.path().join("cargo");
    let cargo_archive =
        cargo_home.join("registry/cache/index.crates.io-1949cf8c6b5b557f/c-1.0.0.crate");
    std::fs::create_dir_all(cargo_archive.parent().unwrap()).expect("cargo cache");
    let bytes = archive();
    let sha256 = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    std::fs::write(&cargo_archive, bytes).expect("archive");
    let locks = super::FetchStorage::default();
    let env = env(home.to_str().unwrap(), cargo_home.to_str().unwrap(), &locks);
    let lock = lock_text(&sha256);
    let mut lockfile = Lockfile::read(lock.as_bytes().to_vec(), &locks).expect("lock");
    let unit = unit_c(&lockfile.units);
    let name = fetch_task::name(unit);
    let path = record_path(&unit.key());
    assert!(matches!(run(&mut lockfile, &env, name).expect("first worktree"), Did::Done(_)));
    let record = sources_dir(&env).expect("sources").join(&path);
    assert!(record.exists(), "the shared source store, not a checkout, owns the record");
    std::fs::remove_file(cargo_archive).expect("remove cargo cache");
    let first = std::fs::read(&record).expect("first record");
    let mut lockfile = Lockfile::read(lock.as_bytes().to_vec(), &locks).expect("lock");
    assert!(matches!(run(&mut lockfile, &env, name).expect("second worktree"), Did::Done(_)));
    assert_eq!(std::fs::read(record).expect("shared record"), first);
}

#[cfg(feature = "fetch")]
#[test]
fn private_sparse_registry_crate_fetch_attaches_auth_and_reports_401_redacted() {
    use blaze_fetch::auth::{
        AUTHORIZATION_HEADER, CredentialsFiles, NoCredentialProcess, ResolveInput, ResolveOutcome,
        resolve_credential,
    };
    use blaze_fetch::fetch::{Ask, CrateOrigin, Outcome, Why};
    use blaze_fetch::{FetchIo, Limits, Machine, Method, Reply, Reserved, StoreFailure, Woke};
    use blaze_ids::ContentId;
    use blaze_manifest::lock::LockId;
    use std::collections::{HashMap, VecDeque};

    const INDEX: &str = "sparse+https://private.corp.example/index/";
    const DOWNLOAD: &str = "https://private.corp.example/crates/{crate}/{version}/download";
    const GOOD: &str = "private_crate_tok_valid_777";
    const BAD: &str = "private_crate_tok_expired_111";

    struct Spy {
        expected: &'static str,
        archive: std::vec::Vec<u8>,
        pending: VecDeque<(Ask, Option<std::string::String>)>,
        seen: std::vec::Vec<(std::string::String, Option<std::string::String>)>,
        stored: HashMap<ContentId, std::vec::Vec<u8>>,
    }
    impl FetchIo for Spy {
        fn now(&self) -> u64 {
            0
        }
        fn lookup(&mut self, key: &ContentId) -> bool {
            self.stored.contains_key(key)
        }
        fn put(&mut self, key: &ContentId, record: &[u8]) -> Result<(), StoreFailure> {
            self.stored.insert(*key, record.to_vec());
            Ok(())
        }
        fn send(
            &mut self,
            ask: Ask,
            _: Method,
            url: &str,
            headers: &[(&str, &str)],
            _: &[u8],
            _: u64,
            _: u64,
        ) {
            let token = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(AUTHORIZATION_HEADER))
                .map(|(_, value)| std::string::String::from(*value));
            self.seen.push((url.to_owned(), token.clone()));
            self.pending.push_back((ask, token));
        }
        fn git(&mut self, _: Ask, _: &str, _: blaze_fetch::Oid, _: u64, _: u64) {
            panic!("crate fetch must not use git");
        }
        fn wait(&mut self, _: Option<u64>) -> Woke<'_> {
            let Some((ask, token)) = self.pending.pop_front() else { return Woke::Due };
            let (status, bytes) = if token.as_deref() == Some(self.expected) {
                (200, self.archive.as_slice())
            } else {
                (401, b"Unauthorized".as_slice())
            };
            Woke::Answer { ask, reply: Reply::Body { status, bytes } }
        }
        fn keep(&mut self, _: u32) {}
        fn reserve(
            &mut self,
            _: u32,
            _: &ContentId,
            _: u64,
            _: &mut dyn FnMut(&[u8], Result<&mut [u8], StoreFailure>) -> Option<u64>,
        ) -> Reserved {
            Reserved::Abandoned
        }
    }
    let temp = tempfile::tempdir_in(".").expect("cargo home");
    let credentials = temp.path().join("credentials.toml");
    std::fs::write(&credentials, format!("[registries.corp]\ntoken = \"{GOOD}\"\n"))
        .expect("write real credentials");
    let credentials_text = std::fs::read_to_string(&credentials).expect("read credentials");
    let input = ResolveInput::new(
        "corp",
        INDEX,
        CredentialsFiles {
            credentials_toml: Some(&credentials_text),
            ..CredentialsFiles::default()
        },
    );
    let credential =
        resolve_credential(&input, &blaze_fetch::auth::NoEnv, &mut NoCredentialProcess)
            .expect("credential from real file");
    assert!(matches!(credential, ResolveOutcome::Found(_)));
    let bytes = archive();
    let sha256 = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let units =
        [Unit::Crate { package: LockId(0), name: "c", version: OwnString::from("1.0.0"), sha256 }];
    let mut limits = Limits::REAL;
    limits.reserve_from = u64::MAX;
    limits.peer_race = false;
    let mut machine = Machine::wanting(units.as_slice().into(), limits);
    machine.set_crate_origin(0, CrateOrigin::from_outcome(INDEX, DOWNLOAD, true, credential));
    let spy = || Spy {
        expected: GOOD,
        archive: bytes.to_vec(),
        pending: VecDeque::new(),
        seen: std::vec::Vec::new(),
        stored: HashMap::new(),
    };
    let mut network = spy();
    let outcome =
        super::net::settle_unit(&mut machine, &mut network, 0, 1_000_000, super::net::STEPS_MOST)
            .expect("authenticated fetch");
    assert!(matches!(outcome, Outcome::Fetched { .. }), "{outcome:?}");
    assert_eq!(
        network.seen,
        [(
            "https://private.corp.example/crates/c/1.0.0/download".to_owned(),
            Some(GOOD.to_owned()),
        )]
    );
    assert!(network.stored.contains_key(&units[0].key()));

    let mut machine = Machine::wanting(units.as_slice().into(), limits);
    let input = ResolveInput::new("corp", INDEX, CredentialsFiles::default());
    let env: &[(&str, &str)] = &[("CARGO_REGISTRIES_CORP_TOKEN", BAD)];
    let credential =
        resolve_credential(&input, &env, &mut NoCredentialProcess).expect("bad token source");
    machine.set_crate_origin(0, CrateOrigin::from_outcome(INDEX, DOWNLOAD, true, credential));
    let mut network = spy();
    let outcome =
        super::net::settle_unit(&mut machine, &mut network, 0, 1_000_000, super::net::STEPS_MOST)
            .expect("401 outcome");
    assert_eq!(outcome, Outcome::Failed(Why::Status { status: 401 }));
    let info = machine.unauthorized(0).expect("structured unauthorized report");
    let rendered = std::format!("{}", info);
    assert!(rendered.as_str().contains("corp"));
    assert!(rendered.as_str().contains("CARGO_REGISTRIES_CORP_TOKEN"));
    assert!(!rendered.as_str().contains(BAD));
    assert!(!rendered.as_str().contains(GOOD));
}

#[cfg(feature = "fetch")]
#[test]
fn fetch_step_budget_resets_on_progress_and_catches_stuck_unit() {
    use blaze_fetch::fetch::{Ask, Outcome};
    use blaze_fetch::{
        FetchIo, Limits, Machine, Method, NetFailure, Reply, Reserved, StoreFailure, Woke,
    };
    use blaze_ids::ContentId;
    use blaze_manifest::lock::LockId;
    use std::collections::VecDeque;

    struct ScriptedIo {
        pending: VecDeque<Ask>,
        waits_per_answer: u32,
        waits_since_answer: u32,
        total_waits: u64,
        stuck: bool,
    }
    impl FetchIo for ScriptedIo {
        fn now(&self) -> u64 {
            0
        }
        fn lookup(&mut self, _: &ContentId) -> bool {
            false
        }
        fn put(&mut self, _: &ContentId, _: &[u8]) -> Result<(), StoreFailure> {
            Ok(())
        }
        fn send(
            &mut self,
            ask: Ask,
            _: Method,
            _: &str,
            _: &[(&str, &str)],
            _: &[u8],
            _: u64,
            _: u64,
        ) {
            self.pending.push_back(ask);
        }
        fn git(&mut self, _: Ask, _: &str, _: blaze_fetch::Oid, _: u64, _: u64) {
            panic!("only registry crates are queued");
        }
        fn wait(&mut self, _: Option<u64>) -> Woke<'_> {
            self.total_waits += 1;
            if self.stuck {
                return Woke::Other;
            }
            self.waits_since_answer += 1;
            if self.waits_since_answer < self.waits_per_answer {
                return Woke::Other;
            }
            self.waits_since_answer = 0;
            match self.pending.pop_front() {
                Some(ask) => Woke::Answer { ask, reply: Reply::Failed(NetFailure::Connect) },
                None => Woke::Other,
            }
        }
        fn keep(&mut self, _: u32) {}
        fn reserve(
            &mut self,
            _: u32,
            _: &ContentId,
            _: u64,
            _: &mut dyn FnMut(&[u8], Result<&mut [u8], StoreFailure>) -> Option<u64>,
        ) -> Reserved {
            Reserved::Abandoned
        }
    }

    let mut limits = Limits::REAL;
    limits.peer_race = false;
    const MANY: u32 = 650;
    let mut units = blaze_run::guarded::GuardedVec::with_capacity(MANY as usize);
    for i in 0..MANY {
        let mut sha = [0; 32];
        sha[..4].copy_from_slice(&i.to_le_bytes());
        let mut version = OwnString::new();
        _ = core::fmt::Write::write_fmt(&mut version, format_args!("0.1.{}", i));
        units.push(Unit::Crate { package: LockId(i), name: "dep", version, sha256: sha });
    }
    let io = || ScriptedIo {
        pending: VecDeque::new(),
        waits_per_answer: 2,
        waits_since_answer: 0,
        total_waits: 0,
        stuck: false,
    };
    let mut machine = Machine::wanting(units.as_slice().into(), limits);
    let mut sequential = io();
    for at in 0..MANY {
        assert!(!matches!(
            super::net::settle_unit(
                &mut machine,
                &mut sequential,
                at,
                1_000_000,
                super::net::STEPS_MOST
            )
            .expect("progress"),
            Outcome::Pending
        ));
    }
    assert!(sequential.total_waits > super::net::STEPS_MOST);
    assert_eq!(machine.settled(), u64::from(MANY));

    let mut machine = Machine::wanting(units.as_slice().into(), limits);
    for at in 0..MANY {
        machine.want(at);
    }
    let mut queued = io();
    assert!(!matches!(
        super::net::settle_unit(
            &mut machine,
            &mut queued,
            MANY - 1,
            1_000_000,
            super::net::STEPS_MOST
        )
        .expect("queued progress"),
        Outcome::Pending
    ));
    assert!(queued.total_waits > super::net::STEPS_MOST);

    let stuck = [Unit::Crate {
        package: LockId(0),
        name: "stuck-dep",
        version: OwnString::from("0.4.2"),
        sha256: [7; 32],
    }];
    let mut machine = Machine::wanting(stuck.as_slice().into(), limits);
    let mut stalled = ScriptedIo { stuck: true, ..io() };
    match super::net::settle_unit(&mut machine, &mut stalled, 0, 1_000_000, super::net::STEPS_MOST)
    {
        Err(crate::CliError::FetchStalled { unit, steps }) => {
            assert_eq!(steps, super::net::STEPS_MOST);
            assert_eq!(unit.as_str(), "crate stuck-dep 0.4.2");
        }
        Err(error) => panic!("unexpected stalled error: {error}"),
        Ok(_) => panic!("stuck unit must fail with its name"),
    }
}
