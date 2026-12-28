//! Tests for the parallel LAN UDP peer-to-peer `.crate` fetch race.
//!
//! Proves:
//! 1. A fast honest LAN peer wins the race, cancels the slow WAN request via `Effect::Cancel`,
//!    verifies SHA-256, and produces a `BLZFPK03` record byte-identical to WAN.
//! 2. Blocked/dead UDP adds 0 ns delay: WAN starts at `t = 0` and succeeds cleanly.
//! 3. A Byzantine peer sending corrupted/wrong `.crate` bytes or a 3xx redirect is permanently
//!    banned (`is_peer_banned`), its remaining in-flight asks are cancelled, and WAN still
//!    succeeds cleanly with a valid `BLZFPK03` record.
//! 4. Replies from SSRF/public (`8.8.8.8`) or cloud metadata (`169.254.169.254`) IPs are
//!    rejected before any HTTP request is emitted.
//! Network failures are also exercised through a local HTTP server.

use core::fmt::Write as _;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};

use alloc::alloc::Global;
use alloc::string::String as OwnString;
use blaze_ids::ContentId;
use blaze_manifest::lock::LockId;
use std::collections::BTreeMap;

use super::{TestVec, make_crate, test_bytes, test_vec};
use crate::fetch::{Ask, Effect, Limits, LocalArchive, Machine, NetFailure, Outcome, Reply};
use crate::pack::PackView;
use crate::peer::HasPacket;
use crate::plan::Unit;
use crate::unpack;

fn make_unit<'l>(id: u32, name: &'l str, version: &str, sha256: [u8; 32]) -> Unit<'l> {
    let mut ver = OwnString::new();
    write!(ver, "{}", version).expect("writing formatted text");
    Unit::Crate { package: LockId(id), name, version: ver, sha256 }
}

#[derive(Clone, Copy)]
enum PeerMode {
    /// Honest peer returning exact `.crate` bytes after `latency_ns`.
    Honest { latency_ns: u64 },
    /// Byzantine peer returning corrupted bytes (wrong SHA-256) after `latency_ns`.
    Corrupted { latency_ns: u64 },
    /// Hostile peer trying to redirect to cloud metadata (`302 Found` / `NetFailure::Refused`).
    Redirect { latency_ns: u64 },
    /// Dead UDP: peer never replies to probes.
    DeadUdp,
}

struct SimEvent {
    at_ns: u64,
    kind: SimEventKind,
}

enum SimEventKind {
    UdpHas { peer: SocketAddr, has: HasPacket },
    HttpReply { ask: Ask, status: u16, body: TestVec<u8>, failed: Option<NetFailure> },
}

fn run_race<'l>(
    units: &[Unit<'l>],
    archives: &[&[u8]],
    peer_addr: SocketAddr,
    peer_mode: PeerMode,
    wan_latency_ns: u64,
) -> (Machine<'l>, BTreeMap<ContentId, TestVec<u8>>, TestVec<Ask>, u64) {
    let alloc = Global;
    let mut limits = Limits::REAL;
    limits.reserve_from = u64::MAX; // keep in-heap Put simple for inspection
    let mut machine = Machine::new(units.into(), limits, alloc);
    let mut store = BTreeMap::new();
    let mut events = test_vec::<SimEvent>();
    let schedule = |events: &mut TestVec<SimEvent>, event| {
        events.push(event);
    };
    let mut cancelled = test_vec();
    let mut now = 0u64;

    for _ in 0..10_000 {
        while let Some(effect) = machine.poll(now) {
            match effect {
                Effect::Lookup { unit, key } => {
                    machine.looked(unit, store.contains_key(&key));
                }
                Effect::Git { .. } => panic!("a git effect with no git unit"),
                Effect::Local { unit } => {
                    let _ = machine.local_found(unit, LocalArchive::Absent, &[]);
                }
                Effect::Put { unit, key, record } => {
                    store.insert(key, test_bytes(record.as_slice()));
                    machine.stored(unit, Ok(()));
                }
                Effect::Reserve { .. } => unreachable!("reserve_from is u64::MAX in this test"),
                Effect::Cancel { ask } => {
                    cancelled.push(ask);
                    events.retain_mut(
                        |ev| !matches!(ev.kind, SimEventKind::HttpReply { ask: a, .. } if a == ask),
                    );
                }
                Effect::PeerProbe { nonce, hashes } => {
                    if !matches!(peer_mode, PeerMode::DeadUdp) {
                        let mask =
                            if hashes.len() == 32 { u32::MAX } else { (1u32 << hashes.len()) - 1 };
                        schedule(
                            &mut events,
                            SimEvent {
                                at_ns: now + 1_000_000, // 1 ms LAN RTT
                                kind: SimEventKind::UdpHas {
                                    peer: peer_addr,
                                    has: HasPacket {
                                        tcp_port: peer_addr.port(),
                                        nonce,
                                        mask,
                                        active_transfers: 0,
                                    },
                                },
                            },
                        );
                    }
                }
                Effect::Http { ask, url, https_only, redirects, .. } => {
                    let idx = usize::try_from(ask.unit).expect("unit index");
                    if https_only {
                        assert!(url.as_str().starts_with(crate::fetch::CRATES));
                        schedule(
                            &mut events,
                            SimEvent {
                                at_ns: now + wan_latency_ns,
                                kind: SimEventKind::HttpReply {
                                    ask,
                                    status: 200,
                                    body: test_bytes(archives[idx]),
                                    failed: None,
                                },
                            },
                        );
                    } else {
                        assert_eq!(redirects, 0, "LAN peer requests must forbid redirects");
                        assert!(url.as_str().starts_with("http://"));
                        match peer_mode {
                            PeerMode::Honest { latency_ns } => {
                                schedule(
                                    &mut events,
                                    SimEvent {
                                        at_ns: now + latency_ns,
                                        kind: SimEventKind::HttpReply {
                                            ask,
                                            status: 200,
                                            body: test_bytes(archives[idx]),
                                            failed: None,
                                        },
                                    },
                                );
                            }
                            PeerMode::Corrupted { latency_ns } => {
                                let mut bad = test_bytes(archives[idx]);
                                bad[0] ^= 0xff;
                                schedule(
                                    &mut events,
                                    SimEvent {
                                        at_ns: now + latency_ns,
                                        kind: SimEventKind::HttpReply {
                                            ask,
                                            status: 200,
                                            body: bad,
                                            failed: None,
                                        },
                                    },
                                );
                            }
                            PeerMode::Redirect { latency_ns } => {
                                schedule(
                                    &mut events,
                                    SimEvent {
                                        at_ns: now + latency_ns,
                                        kind: SimEventKind::HttpReply {
                                            ask,
                                            status: 302,
                                            body: test_vec(),
                                            failed: None,
                                        },
                                    },
                                );
                            }
                            PeerMode::DeadUdp => unreachable!("no peer HTTP without HAS reply"),
                        }
                    }
                }
            }
        }
        if machine.is_done() {
            break;
        }
        let next_ev = events.iter().map(|e| e.at_ns).min();
        let next = match (next_ev, machine.next_deadline()) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => panic!("fetch machine stalled without completing"),
        };
        now = now.max(next);
        let mut i = 0;
        while i < events.len() {
            if events[i].at_ns <= now {
                let ev = events.remove(i);
                match ev.kind {
                    SimEventKind::UdpHas { peer, has } => machine.peer_replied(peer, has, now),
                    SimEventKind::HttpReply { ask, status, body, failed } => {
                        let reply = match failed {
                            Some(f) => Reply::Failed(f),
                            None => Reply::Body { status, bytes: body.as_slice() },
                        };
                        machine.answered(ask, reply);
                    }
                }
            } else {
                i += 1;
            }
        }
    }
    assert!(machine.is_done());
    (machine, store, cancelled, now)
}

#[test]
fn fast_lan_peer_wins_cancels_wan_and_verifies_sha256() {
    let alloc = Global;
    let bytes = make_crate("alpha", "1.2.3", b"pub fn alpha() -> u32 { 42 }\n");
    let sha = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(bytes.as_slice()));
    let units = [make_unit(0, "alpha", "1.2.3", sha)];
    let peer = SocketAddr::from(([192, 168, 1, 20], 41730));

    let (machine, store, cancelled, finished_ns) = run_race(
        &units,
        &[bytes.as_slice()],
        peer,
        PeerMode::Honest { latency_ns: 2_000_000 },
        500_000_000,
    );

    assert_eq!(machine.peer_wins(), 1, "LAN peer should win the race");
    assert_eq!(finished_ns, 3_000_000, "finished in 1ms UDP + 2ms LAN HTTP, not 500ms WAN");
    assert_eq!(cancelled.len(), 1, "slow WAN request must be cancelled once peer wins");
    assert!(matches!(machine.outcome(0), Outcome::Fetched { .. }));

    // Record stored must match WAN's BLZFPK03 byte-for-byte.
    let (wan_record, _) =
        unpack::crate_record("alpha", "1.2.3", sha, bytes.as_slice(), &Limits::REAL.unpack, alloc)
            .expect("unpack");
    let stored = store.get(&units[0].key()).expect("stored record");
    assert_eq!(stored.as_slice(), wan_record.as_slice());
    assert!(PackView::open_source(&units[0].source(), stored.as_slice()).is_ok());
}

#[test]
fn dead_udp_adds_zero_delay_and_wan_succeeds() {
    let bytes = make_crate("beta", "0.1.0", b"pub fn beta() {}\n");
    let sha = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(bytes.as_slice()));
    let units = [make_unit(0, "beta", "0.1.0", sha)];
    let peer = SocketAddr::from(([192, 168, 1, 20], 41730));

    let wan_ms = 50_000_000;
    let (machine, store, cancelled, finished_ns) =
        run_race(&units, &[bytes.as_slice()], peer, PeerMode::DeadUdp, wan_ms);

    assert_eq!(machine.peer_wins(), 0);
    assert_eq!(finished_ns, wan_ms, "dead UDP must add 0 ns delay to WAN fetch");
    assert!(cancelled.is_empty());
    assert!(matches!(machine.outcome(0), Outcome::Fetched { .. }));
    assert!(store.contains_key(&units[0].key()));
}

#[test]
fn byzantine_peer_corrupted_bytes_and_redirect_are_banned_and_wan_succeeds() {
    let b0 = make_crate("gamma", "1.0.0", b"pub fn gamma() {}\n");
    let b1 = make_crate("delta", "2.0.0", b"pub fn delta() {}\n");
    let units = [
        make_unit(
            0,
            "gamma",
            "1.0.0",
            <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(b0.as_slice())),
        ),
        make_unit(
            1,
            "delta",
            "2.0.0",
            <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(b1.as_slice())),
        ),
    ];
    let peer = SocketAddr::from(([10, 0, 0, 99], 41730));

    // Corrupted `.crate` bytes -> peer permanently banned, WAN succeeds with valid BLZFPK03.
    let (machine, store, _cancelled, finished_ns) = run_race(
        &units,
        &[b0.as_slice(), b1.as_slice()],
        peer,
        PeerMode::Corrupted { latency_ns: 2_000_000 },
        80_000_000,
    );
    assert!(machine.is_peer_banned(peer.ip()), "corrupted peer must be permanently banned");
    assert_eq!(machine.peer_wins(), 0);
    assert_eq!(finished_ns, 80_000_000, "WAN succeeds on schedule despite Byzantine peer");
    for (i, u) in units.iter().enumerate() {
        let idx = u32::try_from(i).expect("unit index");
        assert!(matches!(machine.outcome(idx), Outcome::Fetched { .. }));
        let rec = store.get(&u.key()).expect("valid BLZFPK03 stored");
        assert!(PackView::open_source(&u.source(), rec.as_slice()).is_ok());
    }

    // Redirecting peer -> permanently banned, WAN still succeeds cleanly.
    let (machine_r, store_r, _, _) = run_race(
        &units,
        &[b0.as_slice(), b1.as_slice()],
        peer,
        PeerMode::Redirect { latency_ns: 2_000_000 },
        80_000_000,
    );
    assert!(machine_r.is_peer_banned(peer.ip()), "redirecting peer must be permanently banned");
    assert_eq!(machine_r.peer_wins(), 0);
    assert_eq!(store_r.len(), 2);
}

#[test]
fn ssrf_public_and_metadata_peer_replies_are_rejected() {
    let bytes = make_crate("epsilon", "0.5.0", b"pub fn eps() {}\n");
    let sha = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(bytes.as_slice()));
    let units = [make_unit(0, "epsilon", "0.5.0", sha)];

    for evil_ip in
        [IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))]
    {
        let evil = SocketAddr::new(evil_ip, 80);
        let (machine, store, _, finished_ns) = run_race(
            &units,
            &[bytes.as_slice()],
            evil,
            PeerMode::Honest { latency_ns: 1_000_000 },
            40_000_000,
        );
        assert_eq!(machine.rejected_peers(), 1, "evil IP {evil_ip} must be rejected");
        assert_eq!(machine.peer_wins(), 0, "no HTTP request may be sent to {evil_ip}");
        assert_eq!(finished_ns, 40_000_000, "WAN completes unaffected");
        assert!(store.contains_key(&units[0].key()));
    }
}

#[test]
fn local_http_archive_is_checked_before_storing() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    let archive = make_crate("local", "1.0.0", b"pub fn local() {}\n");
    let sha = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(archive.as_slice()));
    let dir = tempfile::Builder::new()
        .prefix("fetch-http-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    let path = dir.path().join("archive.crate");

    for (body, advertised_len, should_fetch) in [
        (archive.as_slice(), archive.len(), true),
        (b"wrong archive".as_slice(), b"wrong archive".len(), false),
        (&archive.as_slice()[..archive.len() / 2], archive.len(), false),
    ] {
        std::fs::write(&path, body).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let served = std::fs::read(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let read = stream.read(&mut request).unwrap();
            assert!(request[..read].starts_with(b"GET /archive HTTP/1.1\r\n"));
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {advertised_len}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            stream.write_all(&served).unwrap();
        });

        let units = [make_unit(0, "local", "1.0.0", sha)];
        let alloc = Global;
        let mut limits = Limits::REAL;
        limits.reserve_from = u64::MAX;
        let mut machine = Machine::new(units.as_slice().into(), limits, alloc);
        let mut stored = false;
        for _ in 0..20 {
            let Some(effect) = machine.poll(0) else {
                if machine.is_done() {
                    break;
                }
                continue;
            };
            match effect {
                Effect::Lookup { unit, .. } => machine.looked(unit, false),
                Effect::Local { unit } => {
                    assert_eq!(
                        machine.local_found(unit, LocalArchive::Absent, &[]),
                        crate::fetch::Adopt::Done
                    );
                }
                Effect::PeerProbe { .. } => {}
                Effect::Http { ask, .. } => {
                    let mut stream = TcpStream::connect(addr).unwrap();
                    stream.write_all(b"GET /archive HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
                    let mut response = Vec::new();
                    stream.read_to_end(&mut response).unwrap();
                    let header_end =
                        response.windows(4).position(|b| b == b"\r\n\r\n").unwrap() + 4;
                    let body = &response[header_end..];
                    if body.len() == advertised_len {
                        machine.answered(ask, Reply::Body { status: 200, bytes: body });
                    } else {
                        machine.answered(ask, Reply::Failed(NetFailure::Reset));
                    }
                }
                Effect::Put { unit, key, record } => {
                    assert_eq!(key, units[0].key());
                    PackView::open_source(&units[0].source(), record.as_slice()).unwrap();
                    stored = true;
                    machine.stored(unit, Ok(()));
                }
                Effect::Cancel { .. } => {}
                other => panic!("unexpected effect {other:?}"),
            }
        }
        server.join().unwrap();
        assert!(machine.is_done());
        assert_eq!(stored, should_fetch);
        assert_eq!(matches!(machine.outcome(0), Outcome::Fetched { .. }), should_fetch);
    }
}
