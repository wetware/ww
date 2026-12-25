use crate::survey_engine::{
    self, Action, Codec, Config, ConfigError, Engine, Message, Timing, WireError, MAX_PACKET_BYTES,
    PROTOCOL_VERSION,
};
use std::{
    collections::BTreeSet,
    hint::black_box,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Instant,
};

fn peer(byte: u8) -> Vec<u8> {
    let mut bytes = vec![byte; 34];
    bytes[0] = 0x12;
    bytes[1] = 0x20;
    bytes
}

fn source(last: u8) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)), 49_001)
}

fn config(codec: Codec) -> Config {
    Config {
        namespace: b"wetware".to_vec(),
        local_peer: peer(1),
        local_origin: 0x1122_3344,
        tcp_port: 43_144,
        seed: 42,
        codec,
        timing: Timing::default(),
    }
}

fn messages() -> [Message; 2] {
    [
        Message::Request {
            namespace: b"wetware".to_vec(),
            origin: 0x1122_3344,
            peer_id: peer(1),
        },
        Message::Advertisement {
            namespace: b"wetware".to_vec(),
            origin: 0x1122_3344,
            peer_id: peer(1),
            tcp_port: 43_144,
        },
    ]
}

#[test]
fn wire_vectors_round_trip_and_reject_malformed_input() {
    let compact_request = Message::Request {
        namespace: b"ww".to_vec(),
        origin: 0x0102_0304,
        peer_id: vec![1, 2],
    };
    assert_eq!(
        survey_engine::encode(Codec::Compact, &compact_request).unwrap(),
        [1, 0, 1, 2, 3, 4, 2, b'w', b'w', 2, 1, 2]
    );
    let compact_advertisement = Message::Advertisement {
        namespace: b"ww".to_vec(),
        origin: 0x0102_0304,
        peer_id: vec![1, 2],
        tcp_port: 0x1234,
    };
    assert_eq!(
        survey_engine::encode(Codec::Compact, &compact_advertisement).unwrap(),
        [1, 1, 1, 2, 3, 4, 2, b'w', b'w', 2, 1, 2, 0x12, 0x34]
    );
    for (name, message, expected) in [
        (
            "request",
            &compact_request,
            "1007500102f10104030201110512410401037777110112030102",
        ),
        (
            "advertisement",
            &compact_advertisement,
            "1008500102f501010403020111051251040101037777033412110112030102",
        ),
    ] {
        let bytes = survey_engine::encode(Codec::CapnpPacked, message).unwrap();
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        println!("capnp_packed_{name}_hex={hex}");
        assert_eq!(hex, expected);
    }

    for codec in [Codec::CapnpPacked, Codec::Compact] {
        for message in messages() {
            let bytes = survey_engine::encode(codec, &message).unwrap();
            assert!(!bytes.is_empty() && bytes.len() <= MAX_PACKET_BYTES);
            assert_eq!(survey_engine::decode(codec, &bytes).unwrap(), message);
        }
    }
    let capnp = survey_engine::encode(Codec::CapnpPacked, &messages()[0]).unwrap();
    let compact = survey_engine::encode(Codec::Compact, &messages()[0]).unwrap();
    assert_ne!(capnp, compact);
    assert!(survey_engine::decode(Codec::Compact, &capnp).is_err());
    assert!(survey_engine::decode(Codec::CapnpPacked, &compact).is_err());

    for codec in [Codec::CapnpPacked, Codec::Compact] {
        let valid = survey_engine::encode(codec, &messages()[1]).unwrap();
        for end in 0..valid.len() {
            assert!(
                survey_engine::decode(codec, &valid[..end]).is_err(),
                "{codec:?} accepted prefix {end}"
            );
        }
        let mut trailing = valid.clone();
        trailing.push(0);
        assert_eq!(
            survey_engine::decode(codec, &trailing).unwrap_err(),
            WireError::Trailing
        );
        assert_eq!(
            survey_engine::decode(codec, &[0; MAX_PACKET_BYTES + 1]).unwrap_err(),
            WireError::TooLarge
        );
        let mut wrong_version = valid.clone();
        if codec == Codec::Compact {
            wrong_version[0] = PROTOCOL_VERSION + 1;
            assert_eq!(
                survey_engine::decode(codec, &wrong_version).unwrap_err(),
                WireError::UnsupportedVersion(PROTOCOL_VERSION + 1)
            );
        } else {
            assert!(survey_engine::decode(codec, &[0xff; 12]).is_err());
        }
    }
    let mut wrong_kind = survey_engine::encode(Codec::Compact, &messages()[0]).unwrap();
    wrong_kind[1] = 9;
    assert_eq!(
        survey_engine::decode(Codec::Compact, &wrong_kind).unwrap_err(),
        WireError::InvalidKind(9)
    );
    let mut zero_port = survey_engine::encode(Codec::Compact, &messages()[1]).unwrap();
    let last = zero_port.len() - 2;
    zero_port[last] = 0;
    zero_port[last + 1] = 0;
    assert_eq!(
        survey_engine::decode(Codec::Compact, &zero_port).unwrap_err(),
        WireError::InvalidPort
    );

    let invalid = [
        Message::Request {
            namespace: vec![],
            origin: 0,
            peer_id: peer(1),
        },
        Message::Request {
            namespace: vec![b'x'; 65],
            origin: 0,
            peer_id: peer(1),
        },
        Message::Request {
            namespace: b"n".to_vec(),
            origin: 0,
            peer_id: vec![1],
        },
        Message::Request {
            namespace: b"n".to_vec(),
            origin: 0,
            peer_id: vec![1; 65],
        },
        Message::Advertisement {
            namespace: b"n".to_vec(),
            origin: 0,
            peer_id: peer(1),
            tcp_port: 0,
        },
    ];
    for message in invalid {
        for codec in [Codec::CapnpPacked, Codec::Compact] {
            assert!(survey_engine::encode(codec, &message).is_err());
        }
    }

    let mut bad = config(Codec::Compact);
    bad.namespace.clear();
    assert_eq!(Engine::new(bad).err(), Some(ConfigError::InvalidNamespace));
    let mut bad = config(Codec::Compact);
    bad.local_peer = vec![1];
    assert_eq!(Engine::new(bad).err(), Some(ConfigError::InvalidPeer));
    let mut bad = config(Codec::Compact);
    bad.tcp_port = 0;
    assert_eq!(Engine::new(bad).err(), Some(ConfigError::InvalidPort));
    let mut bad = config(Codec::Compact);
    bad.timing.refresh_min_ms = 0;
    assert_eq!(Engine::new(bad).err(), Some(ConfigError::InvalidRefresh));
    let mut bad = config(Codec::Compact);
    bad.timing.suppression = 0;
    assert_eq!(
        Engine::new(bad).err(),
        Some(ConfigError::InvalidSuppression)
    );
    let mut bad = config(Codec::Compact);
    bad.timing.request_offsets_ms = vec![0, 100, 100];
    assert_eq!(
        Engine::new(bad).err(),
        Some(ConfigError::InvalidRequestOffsets)
    );
}

#[test]
fn framing_sizes_and_encoding_cost() {
    println!("protocol_version={PROTOCOL_VERSION}");
    const ITERATIONS: u32 = 20_000;
    for codec in [Codec::CapnpPacked, Codec::Compact] {
        for (name, message) in messages().iter().enumerate() {
            let bytes = survey_engine::encode(codec, message).unwrap();
            let encode_start = Instant::now();
            for _ in 0..ITERATIONS {
                let message = black_box(message);
                black_box(survey_engine::encode(codec, message).unwrap());
            }
            let encode_ns = encode_start.elapsed().as_nanos() / u128::from(ITERATIONS);
            let decode_start = Instant::now();
            for _ in 0..ITERATIONS {
                let input = black_box(bytes.as_slice());
                black_box(survey_engine::decode(codec, input).unwrap());
            }
            let decode_ns = decode_start.elapsed().as_nanos() / u128::from(ITERATIONS);
            println!(
                "codec={codec:?} kind={} bytes={} encode_ns={} decode_ns={}",
                if name == 0 {
                    "request"
                } else {
                    "advertisement"
                },
                bytes.len(),
                encode_ns,
                decode_ns
            );
            assert_eq!(survey_engine::decode(codec, &bytes).unwrap(), *message);
        }
    }
}

#[test]
fn deterministic_startup_jitter_and_refresh_bounds() {
    let mut deadlines = BTreeSet::new();
    for seed in 0..128 {
        let mut config = config(Codec::Compact);
        config.seed = seed;
        config.timing.request_offsets_ms = vec![0];
        let mut first = Engine::new(config.clone()).unwrap();
        let second = Engine::new(config).unwrap();
        let deadline = first.startup_deadline().unwrap();
        assert!(deadline <= 14);
        assert_eq!(deadline, second.startup_deadline().unwrap());
        deadlines.insert(deadline);
        if deadline > 0 {
            let mut actions = Vec::new();
            first.advance_to(deadline - 1, &mut actions);
            assert!(actions.is_empty());
        }
        let mut actions = Vec::new();
        first.advance_to(deadline, &mut actions);
        assert_eq!(actions.len(), 2);
        assert!(matches!(
            actions[0],
            Action::Publish(Message::Request { .. })
        ));
        assert!(matches!(
            actions[1],
            Action::Publish(Message::Advertisement { .. })
        ));
        let refresh = first.next_deadline().unwrap();
        assert!((deadline + 15_000..=deadline + 30_000).contains(&refresh));
        let mut actions = Vec::new();
        first.advance_to(refresh, &mut actions);
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            actions[0],
            Action::Publish(Message::Advertisement { .. })
        ));
        let next = first.next_deadline().unwrap();
        assert!((refresh + 15_000..=refresh + 30_000).contains(&next));
    }
    assert!(deadlines.len() > 1);
}

#[test]
fn reply_delay_and_distinct_advertisement_suppression() {
    let mut delays = BTreeSet::new();
    for seed in 0..1024 {
        let mut config = config(Codec::Compact);
        config.seed = seed;
        config.timing.request_offsets_ms = vec![0];
        let mut engine = Engine::new(config).unwrap();
        let startup = engine.startup_deadline().unwrap();
        let mut actions = Vec::new();
        engine.advance_to(startup, &mut actions);
        let request = survey_engine::encode(
            Codec::Compact,
            &Message::Request {
                namespace: b"wetware".to_vec(),
                origin: 7,
                peer_id: peer(2),
            },
        )
        .unwrap();
        actions.clear();
        engine
            .receive(startup, &request, source(9), &mut actions)
            .unwrap();
        if actions
            .iter()
            .any(|action| matches!(action, Action::Publish(Message::Advertisement { .. })))
        {
            delays.insert(0);
            continue;
        }
        let due = engine.next_deadline().unwrap();
        assert!(due >= startup && due <= startup + 40);
        delays.insert(due - startup);
        if due > startup {
            actions.clear();
            engine.advance_to(due - 1, &mut actions);
            assert!(actions.is_empty());
        }
        actions.clear();
        engine.advance_to(due, &mut actions);
        assert!(actions
            .iter()
            .any(|action| matches!(action, Action::Publish(Message::Advertisement { .. }))));
    }
    assert!(delays.contains(&0) && delays.contains(&40));

    // Zero delay emits the reply during receive().
    let mut immediate = config(Codec::Compact);
    immediate.timing.reply_delay_max_ms = 0;
    let mut engine = Engine::new(immediate).unwrap();
    let startup = engine.startup_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(startup, &mut actions);
    actions.clear();
    let request = survey_engine::encode(
        Codec::Compact,
        &Message::Request {
            namespace: b"wetware".to_vec(),
            origin: 7,
            peer_id: peer(2),
        },
    )
    .unwrap();
    engine
        .receive(startup, &request, source(9), &mut actions)
        .unwrap();
    assert!(actions
        .iter()
        .any(|action| matches!(action, Action::Publish(Message::Advertisement { .. }))));

    // Three distinct advertisements cancel a pending reply. Duplicates of
    // one peer do not, and self advertisements do not count.
    for duplicate in [false, true] {
        let mut isolated = config(Codec::Compact);
        isolated.timing.request_offsets_ms = vec![0];
        let mut engine = Engine::new(isolated).unwrap();
        let startup = engine.startup_deadline().unwrap();
        let mut actions = Vec::new();
        engine.advance_to(startup, &mut actions);
        actions.clear();
        engine
            .receive(startup, &request, source(9), &mut actions)
            .unwrap();
        let reply_deadline = engine.next_deadline().unwrap();
        let advertisement = |byte: u8| {
            survey_engine::encode(
                Codec::Compact,
                &Message::Advertisement {
                    namespace: b"wetware".to_vec(),
                    origin: u32::from(byte),
                    peer_id: peer(byte),
                    tcp_port: 43_144,
                },
            )
            .unwrap()
        };
        let peers: Vec<u8> = if duplicate {
            vec![3, 3, 3]
        } else {
            vec![3, 4, 5]
        };
        for byte in peers {
            actions.clear();
            engine
                .receive(startup + 1, &advertisement(byte), source(9), &mut actions)
                .unwrap();
            assert!(actions
                .iter()
                .any(|action| matches!(action, Action::Nominate { .. })));
        }
        if duplicate {
            assert_eq!(engine.next_deadline().unwrap(), reply_deadline);
            actions.clear();
            engine.advance_to(reply_deadline, &mut actions);
            assert!(actions
                .iter()
                .any(|action| matches!(action, Action::Publish(Message::Advertisement { .. }))));
        } else {
            assert!(engine.next_deadline().unwrap() > reply_deadline);
            actions.clear();
            engine.advance_to(reply_deadline, &mut actions);
            assert!(!actions
                .iter()
                .any(|action| matches!(action, Action::Publish(Message::Advertisement { .. }))));
            assert_eq!(engine.counters().suppressed_replies, 1);
        }
    }
}

#[test]
fn passive_learning_self_namespace_and_malformed_isolation() {
    let mut config = config(Codec::Compact);
    config.timing.request_offsets_ms.clear();
    let mut engine = Engine::new(config).unwrap();
    let startup = engine.startup_deadline().unwrap();
    let mut actions = Vec::new();
    engine.advance_to(startup, &mut actions);
    actions.clear();

    let advertisement = survey_engine::encode(
        Codec::Compact,
        &Message::Advertisement {
            namespace: b"wetware".to_vec(),
            origin: 5,
            peer_id: peer(2),
            tcp_port: 43_145,
        },
    )
    .unwrap();
    let observed = source(22);
    engine
        .receive(startup, &advertisement, observed, &mut actions)
        .unwrap();
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        Action::Nominate {
            peer_id,
            destination,
        } => {
            assert_eq!(peer_id, &peer(2));
            assert_eq!(
                *destination,
                SocketAddr::new(observed.ip(), 43_145),
                "source UDP port must not select the TCP destination"
            );
        }
        _ => panic!("expected nomination"),
    }
    assert_eq!(engine.counters().nominations, 1);

    actions.clear();
    engine
        .receive(
            startup,
            &survey_engine::encode(
                Codec::Compact,
                &Message::Advertisement {
                    namespace: b"wetware".to_vec(),
                    origin: 5,
                    peer_id: peer(1),
                    tcp_port: 43_145,
                },
            )
            .unwrap(),
            observed,
            &mut actions,
        )
        .unwrap();
    assert!(actions.is_empty());
    assert_eq!(engine.counters().ignored_self, 1);

    actions.clear();
    engine
        .receive(
            startup,
            &survey_engine::encode(
                Codec::Compact,
                &Message::Advertisement {
                    namespace: b"other".to_vec(),
                    origin: 5,
                    peer_id: peer(2),
                    tcp_port: 43_145,
                },
            )
            .unwrap(),
            observed,
            &mut actions,
        )
        .unwrap();
    assert!(actions.is_empty());
    assert_eq!(engine.counters().ignored_namespace, 1);

    actions.clear();
    assert!(engine
        .receive(startup, &[0xff, 0x00], observed, &mut actions)
        .is_err());
    assert!(actions.is_empty());
    assert_eq!(engine.counters().malformed, 1);
    assert_eq!(engine.counters().nominations, 1);

    // A request-only message yields no nomination.
    actions.clear();
    engine
        .receive(
            startup,
            &survey_engine::encode(
                Codec::Compact,
                &Message::Request {
                    namespace: b"wetware".to_vec(),
                    origin: 5,
                    peer_id: peer(2),
                },
            )
            .unwrap(),
            observed,
            &mut actions,
        )
        .unwrap();
    assert!(!actions
        .iter()
        .any(|action| matches!(action, Action::Nominate { .. })));
}

#[test]
fn bounded_fast_retries_and_compatible_contact() {
    let mut config = config(Codec::Compact);
    config.timing.request_offsets_ms = vec![0, 100, 250, 500];
    config.timing.refresh_min_ms = 15_000;
    config.timing.refresh_max_ms = 15_000;
    let mut engine = Engine::new(config.clone()).unwrap();
    let startup = engine.startup_deadline().unwrap();
    let mut actions = Vec::new();
    let mut requests = Vec::new();
    let mut time = startup;
    engine.advance_to(time, &mut actions);
    for action in actions.drain(..) {
        if matches!(action, Action::Publish(Message::Request { .. })) {
            requests.push(time);
        }
    }
    while let Some(deadline) = engine.next_deadline() {
        if deadline >= startup + 15_000 {
            break;
        }
        time = deadline;
        engine.advance_to(time, &mut actions);
        for action in actions.drain(..) {
            if matches!(action, Action::Publish(Message::Request { .. })) {
                requests.push(time);
            }
        }
    }
    assert_eq!(
        requests,
        [0, 100, 250, 500]
            .into_iter()
            .map(|offset| startup + offset)
            .collect::<Vec<_>>()
    );

    let mut engine = Engine::new(config).unwrap();
    let startup = engine.startup_deadline().unwrap();
    actions.clear();
    engine.advance_to(startup, &mut actions);
    actions.clear();
    engine.on_contact(startup, &mut actions);
    assert!(actions.is_empty());
    assert!(engine.contacted());
    let next = engine.next_deadline().unwrap();
    assert!(next >= startup + 15_000);
    actions.clear();
    engine.advance_to(next, &mut actions);
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        actions[0],
        Action::Publish(Message::Advertisement { .. })
    ));
}

struct SimNode {
    engine: Engine,
    offset: u64,
    source: SocketAddr,
    codec: Codec,
}

struct Simulation {
    nodes: Vec<SimNode>,
    now: u64,
    frames: u64,
    bytes: u64,
    ads: u64,
    requests: u64,
    nominations: Vec<(usize, Vec<u8>, SocketAddr, u64)>,
    deliveries: u64,
}

impl Simulation {
    fn new(nodes: Vec<SimNode>) -> Self {
        Self {
            nodes,
            now: 0,
            frames: 0,
            bytes: 0,
            ads: 0,
            requests: 0,
            nominations: Vec::new(),
            deliveries: 0,
        }
    }

    fn next_time(&self) -> Option<u64> {
        self.nodes
            .iter()
            .filter_map(|node| {
                node.engine
                    .next_deadline()
                    .map(|deadline| node.offset.saturating_add(deadline))
            })
            .min()
    }

    fn collect(
        &mut self,
        node: usize,
        time: u64,
        actions: Vec<Action>,
        pending: &mut Vec<(usize, Vec<u8>)>,
    ) {
        let codec = self.nodes[node].codec;
        for action in actions {
            match action {
                Action::Publish(message) => {
                    let bytes = survey_engine::encode(codec, &message).unwrap();
                    self.frames += 1;
                    self.bytes += bytes.len() as u64;
                    match message {
                        Message::Request { .. } => self.requests += 1,
                        Message::Advertisement { .. } => self.ads += 1,
                    }
                    pending.push((node, bytes));
                }
                Action::Nominate {
                    peer_id,
                    destination,
                } => {
                    self.nominations.push((node, peer_id, destination, time));
                }
            }
        }
    }

    fn step(&mut self, time: u64, mut drop: impl FnMut(usize, usize, u64) -> bool) {
        assert!(time >= self.now);
        self.now = time;
        let mut pending = Vec::new();
        for index in 0..self.nodes.len() {
            if time < self.nodes[index].offset {
                continue;
            }
            let local = time - self.nodes[index].offset;
            let mut actions = Vec::new();
            self.nodes[index].engine.advance_to(local, &mut actions);
            self.collect(index, time, actions, &mut pending);
        }
        let mut rounds = 0;
        while !pending.is_empty() {
            let batch = std::mem::take(&mut pending);
            let mut next = Vec::new();
            for (from, bytes) in batch {
                let sender = self.nodes[from].source;
                for to in 0..self.nodes.len() {
                    if time < self.nodes[to].offset || drop(from, to, time) {
                        continue;
                    }
                    let local = time - self.nodes[to].offset;
                    let mut actions = Vec::new();
                    self.deliveries += 1;
                    let _ = self.nodes[to]
                        .engine
                        .receive(local, &bytes, sender, &mut actions);
                    self.collect(to, time, actions, &mut next);
                }
            }
            pending = next;
            rounds += 1;
            assert!(rounds < 32, "delivery did not settle at {time}");
        }
    }
}

fn sim_node(codec: Codec, last: u8, offset: u64, seed: u64, suppression: usize) -> SimNode {
    let mut config = config(codec);
    config.local_peer = peer(last);
    config.seed = seed;
    config.tcp_port = 43_144 + u16::from(last % 2);
    config.timing.suppression = suppression;
    SimNode {
        engine: Engine::new(config).unwrap(),
        offset,
        source: source(last),
        codec,
    }
}

#[test]
fn simulated_cold_staggered_loss_and_partition_recovery() {
    for codec in [Codec::CapnpPacked, Codec::Compact] {
        // Simultaneous cold start: both advertise at startup jitter and learn
        // each other by max(jitter) <= 14 ms.
        let mut sim = Simulation::new(vec![
            sim_node(codec, 2, 0, 1, 3),
            sim_node(codec, 3, 0, 2, 3),
        ]);
        while let Some(time) = sim.next_time() {
            sim.step(time, |_, _, _| false);
            let a = sim.nominations.iter().any(|n| n.0 == 0);
            let b = sim.nominations.iter().any(|n| n.0 == 1);
            if a && b {
                break;
            }
            assert!(time < 1_000);
        }
        assert!(sim.now <= 14);
        for node in 0..2 {
            let nomination = sim
                .nominations
                .iter()
                .find(|n| n.0 == node)
                .expect("cold start nomination");
            assert_eq!(
                nomination.2,
                SocketAddr::new(
                    sim.nodes[1 - node].source.ip(),
                    sim.nodes[1 - node].engine.config().tcp_port
                )
            );
        }

        // Staggered start: the newcomer advertises and requests; the incumbent
        // replies after its randomized delay. Both learn each other.
        let mut sim = Simulation::new(vec![
            sim_node(codec, 2, 0, 1, 3),
            sim_node(codec, 3, 5_000, 7, 3),
        ]);
        while let Some(time) = sim.next_time() {
            sim.step(time, |_, _, _| false);
            let a = sim.nominations.iter().any(|n| n.0 == 0);
            let b = sim.nominations.iter().any(|n| n.0 == 1);
            if a && b {
                break;
            }
            assert!(time < 6_000);
        }
        assert!(sim.now >= 5_000 && sim.now <= 5_000 + 14 + 40);
        assert!(sim.nominations.iter().all(|n| n.3 >= 5_000));

        // Loss of both nodes' startup packets is repaired by the bounded retry
        // schedule.
        let mut sim = Simulation::new(vec![
            sim_node(codec, 2, 0, 1, 3),
            sim_node(codec, 3, 0, 2, 3),
        ]);
        let mut dropped = 0;
        while let Some(time) = sim.next_time() {
            sim.step(time, |_, _, _| {
                if time < 120 {
                    dropped += 1;
                    true
                } else {
                    false
                }
            });
            let a = sim.nominations.iter().any(|n| n.0 == 0);
            let b = sim.nominations.iter().any(|n| n.0 == 1);
            if a && b {
                break;
            }
            assert!(time < 2_000);
        }
        assert!(dropped > 0);
        assert!(sim.now >= 100 && sim.now <= 1_000);

        // A partition longer than the fast retry schedule heals through
        // independent refresh advertisements after delivery resumes.
        let mut sim = Simulation::new(vec![
            sim_node(codec, 2, 0, 1, 3),
            sim_node(codec, 3, 0, 2, 3),
        ]);
        while let Some(time) = sim.next_time() {
            if time > 1_000 {
                break;
            }
            sim.step(time, |_, _, _| false);
        }
        let before: Vec<_> = sim.nominations.clone();
        let partition_end = 5_000;
        loop {
            let Some(time) = sim.next_time() else {
                panic!("refresh timer disappeared");
            };
            if time > 60_000 {
                panic!("partition did not heal");
            }
            sim.step(time, |_, _, time| time >= 100 && time < partition_end);
            let fresh: Vec<_> = sim
                .nominations
                .iter()
                .filter(|n| n.3 >= partition_end)
                .collect();
            if fresh.iter().any(|n| n.0 == 0) && fresh.iter().any(|n| n.0 == 1) {
                break;
            }
        }
        assert!(!before.is_empty());
        assert!(sim.now <= partition_end + 31_000);
    }
}

#[test]
fn simulation_suppression_and_traffic_measurements() {
    for codec in [Codec::CapnpPacked, Codec::Compact] {
        let run = |suppression: usize| {
            let mut sim = Simulation::new(
                (0..5)
                    .map(|index| sim_node(codec, 2 + index, 0, u64::from(index), suppression))
                    .collect(),
            );
            while let Some(time) = sim.next_time() {
                if time > 100 {
                    break;
                }
                sim.step(time, |_, _, _| false);
            }
            let suppressed: u64 = sim
                .nodes
                .iter()
                .map(|node| node.engine.counters().suppressed_replies)
                .sum();
            (sim.ads, sim.requests, sim.frames, sim.bytes, suppressed)
        };
        let baseline = run(16);
        let survey = run(3);
        println!(
            "codec={codec:?} baseline_ads={} survey_ads={} requests={} frames={} bytes={} suppressed={}",
            baseline.0, survey.0, survey.1, survey.2, survey.3, survey.4
        );
        assert!(survey.4 > 0, "expected suppression cancellations");
        assert!(survey.0 < baseline.0);
        assert_eq!(survey.1, baseline.1);
    }
}

#[test]
fn simulated_newcomer_joins_established_pair() {
    for codec in [Codec::CapnpPacked, Codec::Compact] {
        let mut sim = Simulation::new(vec![
            sim_node(codec, 2, 0, 1, 3),
            sim_node(codec, 3, 0, 2, 3),
            sim_node(codec, 4, 10_000, 3, 3),
        ]);
        let mut incumbent_contact = None;
        loop {
            let Some(time) = sim.next_time() else {
                panic!("timer disappeared");
            };
            sim.step(time, |_, _, _| false);
            if incumbent_contact.is_none() {
                let a = sim.nominations.iter().any(|n| n.0 == 0);
                let b = sim.nominations.iter().any(|n| n.0 == 1);
                if a && b {
                    incumbent_contact = Some(time);
                }
            }
            let newcomer_knows_a = sim
                .nominations
                .iter()
                .any(|n| n.0 == 2 && n.1 == peer(2) && n.3 >= 10_000);
            let newcomer_knows_b = sim
                .nominations
                .iter()
                .any(|n| n.0 == 2 && n.1 == peer(3) && n.3 >= 10_000);
            let a_knows_newcomer = sim
                .nominations
                .iter()
                .any(|n| n.0 == 0 && n.1 == peer(4) && n.3 >= 10_000);
            let b_knows_newcomer = sim
                .nominations
                .iter()
                .any(|n| n.0 == 1 && n.1 == peer(4) && n.3 >= 10_000);
            if newcomer_knows_a && newcomer_knows_b && a_knows_newcomer && b_knows_newcomer {
                break;
            }
            assert!(time < 20_000);
        }
        assert!(incumbent_contact.unwrap() <= 14);
        assert!(sim.now >= 10_000 && sim.now <= 10_000 + 14 + 40);
        assert!(sim
            .nominations
            .iter()
            .any(|n| n.0 == 2 && n.1 == peer(2) && n.3 >= 10_000));
        assert!(sim
            .nominations
            .iter()
            .any(|n| n.0 == 2 && n.1 == peer(3) && n.3 >= 10_000));
    }
}

#[test]
fn dense_simulation_traffic_measurements() {
    for codec in [Codec::CapnpPacked, Codec::Compact] {
        for nodes in [2usize, 10, 100] {
            let mut sim = Simulation::new(
                (0..nodes)
                    .map(|index| {
                        let local = u8::try_from(index + 2).unwrap();
                        sim_node(codec, local, 0, index as u64 + 1, 3)
                    })
                    .collect(),
            );
            while let Some(time) = sim.next_time() {
                if time > 100 {
                    break;
                }
                sim.step(time, |_, _, _| false);
            }
            let suppressed: u64 = sim
                .nodes
                .iter()
                .map(|node| node.engine.counters().suppressed_replies)
                .sum();
            let first_nomination_ms = sim.nominations.iter().map(|n| n.3).min().unwrap_or(0);
            let last_first_nomination_ms = sim
                .nodes
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    sim.nominations
                        .iter()
                        .filter(|n| n.0 == index)
                        .map(|n| n.3)
                        .min()
                        .unwrap_or(u64::MAX)
                })
                .max()
                .unwrap();
            println!(
                "codec={codec:?} nodes={nodes} frames={} bytes={} ads={} requests={} deliveries={} nominations={} suppressed={} first_nomination_ms={} last_first_nomination_ms={}",
                sim.frames,
                sim.bytes,
                sim.ads,
                sim.requests,
                sim.deliveries,
                sim.nominations.len(),
                suppressed,
                first_nomination_ms,
                last_first_nomination_ms
            );
            assert!(sim.frames > 0 && sim.bytes > 0);
            assert!(sim.requests > 0);
            assert!(last_first_nomination_ms <= 14);
        }
    }
}
