use crate::survey_v1_engine::{Action, Config, ConfigError, Engine, OpResult, Timing, WarningKind};
use crate::survey_v1_wire::{
    decode, decode_incoming, eligible, encode, parse_transport, quic_v1_suffix, root_layout,
    tcp_suffix, Advertisement, Incoming, Packet, Transport, WireError, FULL_COVERAGE,
    MAX_PACKET_BYTES,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

fn peer(byte: u8) -> Vec<u8> {
    let mut bytes = vec![byte; 34];
    bytes[0] = 0x12;
    bytes[1] = 0x20;
    bytes
}

fn source(last: u8) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)), 49_001)
}

fn advertisement(byte: u8, ports: &[(Transport, u16)]) -> Advertisement {
    Advertisement {
        peer_id: peer(byte),
        transports: ports
            .iter()
            .map(|(transport, port)| match transport {
                Transport::Tcp => tcp_suffix(*port),
                Transport::QuicV1 => quic_v1_suffix(*port),
            })
            .collect(),
    }
}

fn config() -> Config {
    Config {
        local_peer: peer(1),
        local_origin: 0x1122_3344,
        seed: 42,
        timing: Timing::default(),
    }
}

fn new_engine(connected: bool) -> Engine {
    Engine::new(config(), connected).unwrap()
}

#[test]
fn v1_layout_bounds_and_wire_vectors() {
    assert_eq!(root_layout(), (1, 1));
    assert_eq!(tcp_suffix(2025), [0x06, 0x07, 0xe9]);
    assert_eq!(quic_v1_suffix(2025), [0x91, 0x02, 0x07, 0xe9, 0xcd, 0x03]);
    assert_eq!(
        parse_transport(&[0x06, 0x07, 0xe9]),
        Some((Transport::Tcp, 2025))
    );
    assert_eq!(
        parse_transport(&[0x91, 0x02, 0x07, 0xe9, 0xcd, 0x03]),
        Some((Transport::QuicV1, 2025))
    );
    assert_eq!(parse_transport(&[0x04, 1, 2, 3, 4]), None);
    assert_eq!(parse_transport(&[0x06, 0, 0]), None);

    // Published wire vectors (survey-v1.md "Wire vectors") verified
    // 2026-12-24 against the upstream-identical packed encoder. Pinned so an
    // encoding change cannot silently stale the specification. Do not alter
    // the hex without re-deriving the vectors and updating survey-v1.md.
    const PUBLISHED_VECTORS: [&str; 3] = [
        "1003500101f101040302010000",
        "100c500101f00403020140023105120111150eff12200202020202020302020202020202020202020202020202020202020202020203020211011a070607e9",
        "100e500101f3013804030201400231051201111516ff12200303030303030303030303030303030303030303030303030303030303030303030311051a110532070607e93f910207eacd03",
    ];
    for (index, packet) in [
        Packet {
            request: true,
            distance: 32,
            origin: 0x0102_0304,
            advertisement: None,
        },
        Packet {
            request: false,
            distance: 32,
            origin: 0x0102_0304,
            advertisement: Some(advertisement(2, &[(Transport::Tcp, 2025)])),
        },
        Packet {
            request: true,
            distance: 24,
            origin: 0x0102_0304,
            advertisement: Some(advertisement(
                3,
                &[(Transport::Tcp, 2025), (Transport::QuicV1, 2026)],
            )),
        },
    ]
    .into_iter()
    .enumerate()
    {
        let bytes = encode(&packet).unwrap();
        assert!(bytes.len() <= MAX_PACKET_BYTES);
        assert_eq!(decode(&bytes).unwrap(), packet);
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            hex,
            PUBLISHED_VECTORS[index],
            "published wire vector {index} mismatch"
        );
        println!(
            "SURVEY_V1_WIRE request={} distance={} bytes={} hex={hex}",
            packet.request,
            packet.distance,
            bytes.len()
        );
    }

    for bad in [
        Packet {
            request: false,
            distance: 32,
            origin: 0,
            advertisement: None,
        },
        Packet {
            request: true,
            distance: 33,
            origin: 0,
            advertisement: None,
        },
        Packet {
            request: false,
            distance: 32,
            origin: 0,
            advertisement: Some(Advertisement {
                peer_id: vec![1],
                transports: vec![tcp_suffix(1)],
            }),
        },
        Packet {
            request: false,
            distance: 32,
            origin: 0,
            advertisement: Some(Advertisement {
                peer_id: peer(2),
                transports: vec![],
            }),
        },
        Packet {
            request: false,
            distance: 32,
            origin: 0,
            advertisement: Some(Advertisement {
                peer_id: peer(2),
                transports: vec![vec![0x04, 1, 2, 3, 4]],
            }),
        },
    ] {
        assert!(encode(&bad).is_err());
    }

    let valid = encode(&Packet {
        request: true,
        distance: 32,
        origin: 0,
        advertisement: None,
    })
    .unwrap();
    for end in 0..valid.len() {
        assert!(decode(&valid[..end]).is_err(), "prefix {end}");
    }
    let mut trailing = valid.clone();
    trailing.push(0);
    assert_eq!(decode(&trailing).unwrap_err(), WireError::Trailing);
    assert_eq!(
        decode(&[0; MAX_PACKET_BYTES + 1]).unwrap_err(),
        WireError::TooLarge
    );

    let ineligible = Packet {
        request: true,
        distance: 24,
        origin: 0x0100_0000,
        advertisement: None,
    };
    let bytes = encode(&ineligible).unwrap();
    assert!(matches!(
        decode_incoming(&bytes, 0).unwrap(),
        Incoming::RequestOnlyIneligible
    ));
    let combined = Packet {
        request: true,
        distance: 24,
        origin: 0x0100_0000,
        advertisement: Some(advertisement(2, &[(Transport::Tcp, 2025)])),
    };
    let bytes = encode(&combined).unwrap();
    match decode_incoming(&bytes, 0).unwrap() {
        Incoming::Packet(packet) => {
            assert!(packet.request);
            assert!(packet.advertisement.is_some());
        }
        Incoming::RequestOnlyIneligible => panic!("combined must decode advertisement"),
    }
}

#[test]
fn v1_origin_eligibility_full_coverage_and_monotonicity() {
    assert!(eligible(0, u32::MAX, FULL_COVERAGE));
    assert!(eligible(0x1234_5678, 0x8765_4321, FULL_COVERAGE));
    assert!(eligible(0, 0, 0));
    assert!(!eligible(0, 1, 0));
    for distance in 0..FULL_COVERAGE {
        for xor in [0u32, 1, 0x0100_0000, 0x8000_0000, u32::MAX] {
            let expected = (xor >> distance) == 0;
            assert_eq!(eligible(0, xor, distance), expected);
            if expected {
                for larger in distance + 1..=FULL_COVERAGE {
                    assert!(eligible(0, xor, larger));
                }
            }
        }
    }
    assert!(!eligible(0, 0x0100_0000, 24));
    assert!(eligible(0, 0x0100_0000, 25));
    assert!(!eligible(0, 0x8000_0000, 31));
    assert!(eligible(0, 0x8000_0000, 32));
}

#[test]
fn v1_active_passive_startup_and_jitter_variants() {
    // Ratified provisional default (2026-12-24); the 0-14 and 5-20 variants
    // remain measured comparison evidence.
    let default = Timing::default();
    assert_eq!(
        (
            default.startup_jitter_min_ms,
            default.startup_jitter_max_ms
        ),
        (0, 20)
    );
    for (min, max) in [(0, 20), (0, 14), (5, 20)] {
        let mut cfg = config();
        cfg.timing.startup_jitter_min_ms = min;
        cfg.timing.startup_jitter_max_ms = max;
        let mut seen = std::collections::BTreeSet::new();
        for seed in 0..128 {
            cfg.seed = seed;
            let mut engine = Engine::new(cfg.clone(), false).unwrap();
            engine
                .add_interface(7, vec![tcp_suffix(2025)], 100)
                .unwrap();
            let due = engine.next_deadline().unwrap();
            assert!(due >= 100 + min && due <= 100 + max);
            seen.insert(due - 100);
            let mut actions = Vec::new();
            engine.advance_to(due - 1, &mut actions);
            assert!(actions.is_empty());
            engine.advance_to(due, &mut actions);
            assert_eq!(actions.len(), 1);
            match &actions[0] {
                Action::Publish { generation, packet } => {
                    assert_eq!(*generation, 7);
                    assert!(packet.request);
                    assert_eq!(packet.distance, 32);
                    assert_eq!(packet.origin, cfg.local_origin);
                    assert!(packet.advertisement.is_some());
                }
                other => panic!("unexpected action {other:?}"),
            }
        }
        assert!(seen.len() > 1);
    }

    // Active with no eligible listener sends request-only.
    let mut engine = new_engine(false);
    engine.add_interface(1, vec![], 0).unwrap();
    let due = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(due, &mut actions);
    match &actions[0] {
        Action::Publish { packet, .. } => {
            assert!(packet.request);
            assert!(packet.advertisement.is_none());
        }
        other => panic!("unexpected {other:?}"),
    }

    // Passive at startup sends advertisement alone when eligible.
    let mut engine = new_engine(true);
    engine
        .add_interface(2, vec![quic_v1_suffix(2026)], 0)
        .unwrap();
    let due = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(due, &mut actions);
    match &actions[0] {
        Action::Publish { packet, .. } => {
            assert!(!packet.request);
            assert_eq!(packet.distance, 32);
            assert_eq!(packet.advertisement.as_ref().unwrap().transports.len(), 1);
        }
        other => panic!("unexpected {other:?}"),
    }

    // Passive without a listener stays silent while listening.
    let mut engine = new_engine(true);
    engine.add_interface(3, vec![], 0).unwrap();
    let due = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(due, &mut actions);
    assert!(actions.is_empty());
}

#[test]
fn v1_reply_delay_suppression_and_transport_nominations() {
    let mut engine = new_engine(true);
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let due = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(due, &mut actions);
    actions.clear();

    let request = Packet {
        request: true,
        distance: 32,
        origin: 0x1111_0001,
        advertisement: None,
    };
    engine
        .receive(100, 1, &encode(&request).unwrap(), source(22), &mut actions)
        .unwrap();
    assert!(actions.is_empty());
    let reply_due = engine.next_deadline().unwrap();
    assert!((100..=140).contains(&reply_due));

    // Combined advertisement nominates both transports even when its request
    // is ineligible, but does not schedule a reply.
    let remote_origin = engine.config().local_origin ^ 0x0100_0000;
    let combined = Packet {
        request: true,
        distance: 24,
        origin: remote_origin,
        advertisement: Some(advertisement(
            2,
            &[(Transport::Tcp, 2025), (Transport::QuicV1, 2026)],
        )),
    };
    engine
        .receive(
            101,
            1,
            &encode(&combined).unwrap(),
            source(22),
            &mut actions,
        )
        .unwrap();
    assert_eq!(actions.len(), 2);
    match &actions[0] {
        Action::Nominate {
            transport,
            destination,
            peer_id,
            ..
        } => {
            assert_eq!(*transport, Transport::Tcp);
            assert_eq!(*destination, SocketAddr::new(source(22).ip(), 2025));
            assert_eq!(peer_id, &peer(2));
        }
        other => panic!("unexpected {other:?}"),
    }
    match &actions[1] {
        Action::Nominate {
            transport,
            destination,
            ..
        } => {
            assert_eq!(*transport, Transport::QuicV1);
            assert_eq!(*destination, SocketAddr::new(source(22).ip(), 2026));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(engine.counters().inbound_ineligible, 1);
    assert_eq!(engine.counters().sink_attempted, 2);
    assert_eq!(engine.next_deadline().unwrap(), reply_due);

    // Three distinct subsequent advertisements suppress the pending reply;
    // duplicate advertisements from one peer and self packets do not count.
    actions.clear();
    let ad_peer = |byte: u8| Packet {
        request: false,
        distance: 32,
        origin: 0x2000_0000 + u32::from(byte),
        advertisement: Some(advertisement(byte, &[(Transport::Tcp, 2025)])),
    };
    // The combined peer already counted once; peer 3 duplicates count once,
    // and peer 4 is the third distinct subsequent advertisement.
    for byte in [3, 3, 3] {
        engine
            .receive(
                102,
                1,
                &encode(&ad_peer(byte)).unwrap(),
                source(22),
                &mut actions,
            )
            .unwrap();
    }
    assert_eq!(engine.next_deadline().unwrap(), reply_due);
    actions.clear();
    engine
        .receive(
            102,
            1,
            &encode(&ad_peer(4)).unwrap(),
            source(22),
            &mut actions,
        )
        .unwrap();
    assert_ne!(engine.next_deadline().unwrap(), reply_due);
    assert_eq!(engine.counters().replies_suppressed, 1);
    actions.clear();
    engine.advance_to(reply_due, &mut actions);
    assert!(!actions.iter().any(|action| matches!(
        action,
        Action::Publish {
            packet: Packet { request: false, .. },
            ..
        }
    )));

    // Self advertisement/request are ignored.
    actions.clear();
    let self_packet = Packet {
        request: true,
        distance: 32,
        origin: engine.config().local_origin,
        advertisement: Some(advertisement(1, &[(Transport::Tcp, 2025)])),
    };
    engine
        .receive(
            103,
            1,
            &encode(&self_packet).unwrap(),
            source(22),
            &mut actions,
        )
        .unwrap();
    assert!(actions.is_empty());
    assert_eq!(engine.counters().inbound_self, 1);
}

#[test]
fn v1_pending_reply_dropped_when_listener_withdrawn_before_deadline() {
    // Ratified deadline recheck: a reply scheduled while the listener was
    // present must be dropped when the listener is withdrawn before the reply
    // deadline, and no advertisement-only packet with empty transports may be
    // emitted (it would violate the wire contract).
    let request = Packet {
        request: true,
        distance: 32,
        origin: 0x6666_0001,
        advertisement: None,
    };
    let bytes = encode(&request).unwrap();

    // Seed search: select a seed whose reply-delay draw is greater than zero
    // so the reply is scheduled instead of emitted synchronously. The engine
    // RNG is seeded, so the search is deterministic.
    let selected = (1..=64u64)
        .find(|seed| {
            let mut cfg = config();
            cfg.seed = *seed;
            let mut engine = Engine::new(cfg, true).unwrap();
            engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
            let due = engine.next_deadline().unwrap();
            let mut actions = Vec::new();
            engine.advance_to(due, &mut actions);
            actions.clear();
            engine
                .receive(due, 1, &bytes, source(22), &mut actions)
                .unwrap();
            actions.is_empty()
        })
        .expect("a seed with a nonzero reply-delay draw");

    // Withdrawn before the deadline: the pending reply is dropped silently.
    let mut cfg = config();
    cfg.seed = selected;
    let mut engine = Engine::new(cfg, true).unwrap();
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let due = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(due, &mut actions);
    actions.clear();
    engine
        .receive(due, 1, &bytes, source(22), &mut actions)
        .unwrap();
    assert!(actions.is_empty());
    let reply_due = engine.next_deadline().unwrap();
    assert!(reply_due > due && reply_due <= due + 40);
    engine.listen_suffixes_changed(1, vec![]).unwrap();
    assert!(engine.listen_suffixes(1).unwrap().is_empty());
    actions.clear();
    engine.advance_to(reply_due + 1, &mut actions);
    assert!(
        actions.is_empty(),
        "withdrawn listener must drop the pending reply"
    );

    // Contrast: with the listener retained, the same seed sends the reply.
    let mut cfg = config();
    cfg.seed = selected;
    let mut engine = Engine::new(cfg, true).unwrap();
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let due = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(due, &mut actions);
    actions.clear();
    engine
        .receive(due, 1, &bytes, source(22), &mut actions)
        .unwrap();
    assert!(actions.is_empty());
    let reply_due = engine.next_deadline().unwrap();
    actions.clear();
    engine.advance_to(reply_due, &mut actions);
    assert!(
        actions.iter().any(|action| matches!(
            action,
            Action::Publish {
                packet: Packet { request: false, .. },
                ..
            }
        )),
        "retained listener must send the reply"
    );
}

#[test]
fn v1_refresh_retries_connectivity_and_suffix_updates() {
    let mut cfg = config();
    cfg.timing.retry_offsets_ms = vec![100, 250, 500];
    cfg.timing.refresh_min_ms = 15_000;
    cfg.timing.refresh_max_ms = 15_000;
    let mut engine = Engine::new(cfg, false).unwrap();
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let startup = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(startup, &mut actions);
    assert_eq!(actions.len(), 1);
    let mut request_times = vec![startup];
    let mut next = engine.next_deadline().unwrap();
    while next < startup + 15_000 {
        actions.clear();
        engine.advance_to(next, &mut actions);
        for action in &actions {
            if matches!(
                action,
                Action::Publish {
                    packet: Packet { request: true, .. },
                    ..
                }
            ) {
                request_times.push(next);
            }
        }
        next = engine.next_deadline().unwrap();
    }
    assert_eq!(
        request_times,
        vec![startup, startup + 100, startup + 250, startup + 500]
    );

    // Compatible contact makes the interface passive and cancels retries.
    let mut engine = Engine::new(
        Config {
            timing: Timing {
                retry_offsets_ms: vec![100, 250, 500],
                refresh_min_ms: 15_000,
                refresh_max_ms: 15_000,
                ..Timing::default()
            },
            ..config()
        },
        false,
    )
    .unwrap();
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let startup = engine.next_deadline().unwrap();
    actions.clear();
    engine.advance_to(startup, &mut actions);
    actions.clear();
    engine.set_connected(startup, true, &mut actions);
    assert!(actions.is_empty());
    let refresh = engine.next_deadline().unwrap();
    assert_eq!(refresh, startup + 15_000);
    actions.clear();
    engine.advance_to(refresh, &mut actions);
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        &actions[0],
        Action::Publish {
            packet: Packet { request: false, .. },
            ..
        }
    ));

    // Losing contact resumes active solicitation immediately.
    actions.clear();
    engine.set_connected(refresh, false, &mut actions);
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        &actions[0],
        Action::Publish {
            packet: Packet { request: true, .. },
            ..
        }
    ));
    assert_eq!(engine.counters().requests_scheduled, 2);

    // Listener-only changes preserve the interface state and affect future ads.
    let mut engine = new_engine(true);
    engine.add_interface(1, vec![], 0).unwrap();
    let startup = engine.next_deadline().unwrap();
    actions.clear();
    engine.advance_to(startup, &mut actions);
    assert!(actions.is_empty());
    engine
        .listen_suffixes_changed(1, vec![quic_v1_suffix(2026)])
        .unwrap();
    let refresh = engine.next_deadline().unwrap();
    actions.clear();
    engine.advance_to(refresh, &mut actions);
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        Action::Publish { packet, .. } => {
            assert_eq!(
                packet.advertisement.as_ref().unwrap().transports,
                vec![quic_v1_suffix(2026)]
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    engine.remove_interface(1);
    assert_eq!(engine.next_deadline(), None);
}

#[test]
fn v1_overload_counters_warnings_and_revocation() {
    let mut engine = new_engine(true);
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let startup = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(startup, &mut actions);
    actions.clear();

    // Saturation is explicit, counted, and warned at a bounded rate.
    for _ in 0..5 {
        engine.record_publish(1, OpResult::Saturated, 1_000, &mut actions);
    }
    assert_eq!(engine.counters().publish_saturated, 5);
    assert_eq!(engine.counters().warnings_emitted, 1);
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        actions[0],
        Action::Warn {
            kind: WarningKind::PublishSaturated,
            dropped: 1,
            ..
        }
    ));
    actions.clear();
    engine.record_publish(1, OpResult::Saturated, 2_000, &mut actions);
    assert_eq!(engine.counters().warnings_emitted, 2);
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        actions[0],
        Action::Warn {
            kind: WarningKind::PublishSaturated,
            dropped: 5,
            ..
        }
    ));

    engine.record_publish(1, OpResult::Invalid, 2_000, &mut actions);
    engine.record_publish(1, OpResult::Failed, 2_000, &mut actions);
    assert_eq!(engine.counters().publish_invalid, 1);
    assert_eq!(engine.counters().publish_failed, 1);

    // Revocation stops future publication without immediate retries.
    engine.record_publish(1, OpResult::Revoked, 2_000, &mut actions);
    assert_eq!(engine.counters().publish_revoked, 1);
    assert_eq!(engine.next_deadline(), None);
    actions.clear();
    engine.advance_to(100_000, &mut actions);
    assert!(actions.is_empty());

    // CandidateSink saturation and independent revocation.
    let mut engine = Engine::new(config(), false).unwrap();
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let startup = engine.next_deadline().unwrap();
    actions.clear();
    engine.advance_to(startup, &mut actions);
    actions.clear();
    let ad = Packet {
        request: false,
        distance: 32,
        origin: 7,
        advertisement: Some(advertisement(
            2,
            &[(Transport::Tcp, 2025), (Transport::QuicV1, 2026)],
        )),
    };
    let bytes = encode(&ad).unwrap();
    engine
        .receive(startup + 1, 1, &bytes, source(22), &mut actions)
        .unwrap();
    assert_eq!(actions.len(), 2);
    actions.clear();
    engine.record_sink(1, OpResult::Saturated, startup + 1, &mut actions);
    assert_eq!(engine.counters().sink_saturated, 1);
    assert_eq!(actions.len(), 1);
    actions.clear();
    engine.record_sink(1, OpResult::Revoked, startup + 1, &mut actions);
    assert_eq!(engine.counters().sink_revoked, 1);
    actions.clear();
    engine
        .receive(startup + 2, 1, &bytes, source(22), &mut actions)
        .unwrap();
    assert!(actions.is_empty());
}

#[test]
fn v1_malformed_and_bounds_are_isolated() {
    let mut engine = new_engine(false);
    engine.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    let startup = engine.next_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(startup, &mut actions);
    actions.clear();
    let before = engine.next_deadline();
    assert!(engine
        .receive(startup, 1, &[0xff, 0x00], source(22), &mut actions)
        .is_err());
    assert!(actions.is_empty());
    assert_eq!(engine.next_deadline(), before);
    assert_eq!(engine.counters().inbound_malformed, 1);
    assert!(Engine::new(
        Config {
            local_peer: vec![1],
            ..config()
        },
        false
    )
    .is_err());
    assert_eq!(
        Engine::new(
            Config {
                timing: Timing {
                    retry_offsets_ms: vec![100, 100],
                    ..Timing::default()
                },
                ..config()
            },
            false
        )
        .err(),
        Some(ConfigError::InvalidRetries)
    );
}

#[derive(Default)]
struct PairResult {
    first_send_max: u64,
    candidate_max: u64,
    mutual: u64,
    frames: u64,
    bytes: u64,
    requests: u64,
    /// Replies suppressed by the three-distinct-advertisement rule (the
    /// requests avoided in this simulation). A two-peer simulation cannot
    /// reach the three-distinct threshold, so this stays zero here;
    /// suppression itself is qualified by the dedicated tests.
    suppressed: u64,
    /// Largest traffic burst in a single simulation round.
    peak_round_frames: u64,
    peak_round_bytes: u64,
}

fn simulate_pair(join: bool, jitter: (u64, u64), seed: u64) -> PairResult {
    use crate::survey_v1_wire::encode;
    use std::collections::VecDeque;

    let source_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 44)), 49_001);
    let source_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 45)), 49_002);
    let make_cfg = |peer_byte: u8, origin: u32, seed: u64| Config {
        local_peer: peer(peer_byte),
        local_origin: origin,
        seed,
        timing: Timing {
            startup_jitter_min_ms: jitter.0,
            startup_jitter_max_ms: jitter.1,
            refresh_min_ms: 15_000,
            refresh_max_ms: 15_000,
            ..Timing::default()
        },
    };
    let mut a = Engine::new(make_cfg(11, 0x1111_0000 ^ seed as u32, seed), join).unwrap();
    let mut b = Engine::new(
        make_cfg(22, 0x2222_0000 ^ seed as u32, seed.wrapping_add(997)),
        false,
    )
    .unwrap();
    let start = if join { 1_000 } else { 0 };
    if join {
        a.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
        let established = a.next_deadline().unwrap();
        let mut discard = Vec::new();
        a.advance_to(established, &mut discard);
    } else {
        a.add_interface(1, vec![tcp_suffix(2025)], 0).unwrap();
    }
    b.add_interface(1, vec![quic_v1_suffix(2026)], start)
        .unwrap();
    let mut result = PairResult::default();
    let mut first_send = [None, None];
    let mut candidate = [None, None];
    for _ in 0..100 {
        let next = a.next_deadline().unwrap().min(b.next_deadline().unwrap());
        let frames_before = result.frames;
        let bytes_before = result.bytes;
        let mut actions_a = Vec::new();
        let mut actions_b = Vec::new();
        a.advance_to(next, &mut actions_a);
        b.advance_to(next, &mut actions_b);
        let mut queue: VecDeque<(usize, Vec<u8>)> = VecDeque::new();
        let record = |node: usize,
                      actions: Vec<Action>,
                      at: u64,
                      first_send: &mut [Option<u64>; 2],
                      candidate: &mut [Option<u64>; 2],
                      result: &mut PairResult,
                      queue: &mut VecDeque<(usize, Vec<u8>)>| {
            for action in actions {
                match action {
                    Action::Publish { packet, .. } => {
                        if first_send[node].is_none() {
                            first_send[node] = Some(at);
                        }
                        if packet.request {
                            result.requests += 1;
                        }
                        let bytes = encode(&packet).unwrap();
                        result.frames += 1;
                        result.bytes += bytes.len() as u64;
                        queue.push_back((node, bytes));
                    }
                    Action::Nominate { .. } => {
                        if candidate[node].is_none() {
                            candidate[node] = Some(at);
                        }
                    }
                    Action::Warn { .. } => {}
                }
            }
        };
        record(
            0,
            actions_a,
            next,
            &mut first_send,
            &mut candidate,
            &mut result,
            &mut queue,
        );
        record(
            1,
            actions_b,
            next,
            &mut first_send,
            &mut candidate,
            &mut result,
            &mut queue,
        );
        while let Some((from, bytes)) = queue.pop_front() {
            let (target, source) = if from == 0 {
                (&mut b, source_a)
            } else {
                (&mut a, source_b)
            };
            let mut follow = Vec::new();
            target
                .receive(next, 1, &bytes, source, &mut follow)
                .unwrap();
            let node = 1 - from;
            record(
                node,
                follow,
                next,
                &mut first_send,
                &mut candidate,
                &mut result,
                &mut queue,
            );
        }
        result.peak_round_frames =
            result.peak_round_frames.max(result.frames - frames_before);
        result.peak_round_bytes =
            result.peak_round_bytes.max(result.bytes - bytes_before);
        if candidate[0].is_some() && candidate[1].is_some() {
            result.first_send_max = if join {
                first_send[1].unwrap() - start
            } else {
                first_send[0].unwrap().max(first_send[1].unwrap()) - start
            };
            result.candidate_max = candidate[0].unwrap().max(candidate[1].unwrap()) - start;
            result.mutual = next - start;
            result.suppressed =
                a.counters().replies_suppressed + b.counters().replies_suppressed;
            return result;
        }
    }
    panic!("simulation did not converge");
}

fn pct(values: &mut [u64], p: usize) -> u64 {
    values.sort_unstable();
    values[((values.len() - 1) * p) / 100]
}

#[test]
fn v1_jitter_comparison_simulation() {
    // The ratified provisional default (0-20) first; the previously measured
    // 0-14 and 5-20 variants remain comparative evidence.
    for (label, jitter) in [("0_20", (0, 20)), ("0_14", (0, 14)), ("5_20", (5, 20))] {
        for join in [false, true] {
            let mut first_send = Vec::new();
            let mut candidate = Vec::new();
            let mut mutual = Vec::new();
            let mut frames = Vec::new();
            let mut bytes = Vec::new();
            let mut requests = Vec::new();
            let mut suppressed = Vec::new();
            let mut peak_frames = Vec::new();
            let mut peak_bytes = Vec::new();
            for seed in 0..1_000 {
                let result = simulate_pair(join, jitter, seed);
                first_send.push(result.first_send_max);
                candidate.push(result.candidate_max);
                mutual.push(result.mutual);
                frames.push(result.frames);
                bytes.push(result.bytes);
                requests.push(result.requests);
                suppressed.push(result.suppressed);
                peak_frames.push(result.peak_round_frames);
                peak_bytes.push(result.peak_round_bytes);
            }
            let scenario = if join {
                "join_established"
            } else {
                "cold_start"
            };
            println!(
                "V1_JITTER scenario={scenario} variant={label} first_send_p50={} first_send_p95={} first_send_p99={} candidate_p50={} candidate_p95={} candidate_p99={} mutual_p50={} mutual_p95={} mutual_p99={} frames_mean={:.2} bytes_mean={:.1} requests_mean={:.2} suppressed_mean={:.2} peak_round_frames_max={} peak_round_bytes_max={}",
                pct(&mut first_send.clone(), 50),
                pct(&mut first_send.clone(), 95),
                pct(&mut first_send.clone(), 99),
                pct(&mut candidate.clone(), 50),
                pct(&mut candidate.clone(), 95),
                pct(&mut candidate.clone(), 99),
                pct(&mut mutual.clone(), 50),
                pct(&mut mutual.clone(), 95),
                pct(&mut mutual.clone(), 99),
                frames.iter().sum::<u64>() as f64 / frames.len() as f64,
                bytes.iter().sum::<u64>() as f64 / bytes.len() as f64,
                requests.iter().sum::<u64>() as f64 / requests.len() as f64,
                suppressed.iter().sum::<u64>() as f64 / suppressed.len() as f64,
                peak_frames.iter().max().unwrap(),
                peak_bytes.iter().max().unwrap(),
            );
            assert!(pct(&mut first_send.clone(), 95) <= 20);
            assert!(pct(&mut candidate.clone(), 95) <= 75);
            assert!(pct(&mut mutual.clone(), 95) <= 200);
        }
    }
}
