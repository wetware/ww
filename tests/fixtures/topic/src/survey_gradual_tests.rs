use crate::{
    survey_engine::{self, Codec, Message, WireError},
    survey_gradual::{
        classify_capnp_header, classify_compact_header, decode_capnp, decode_compact, eligible,
        encode_capnp, encode_compact, EarlyDecision, GradualMessage, FULL_COVERAGE,
    },
};
use std::{hint::black_box, time::Instant};

fn peer(byte: u8) -> Vec<u8> {
    let mut bytes = vec![byte; 34];
    bytes[0] = 0x12;
    bytes[1] = 0x20;
    bytes
}

fn request(distance: u8) -> GradualMessage {
    GradualMessage {
        namespace: b"wetware".to_vec(),
        origin: 0x1122_3344,
        peer_id: peer(1),
        advertisement_port: None,
        request_distance: Some(distance),
    }
}

fn advertisement() -> GradualMessage {
    GradualMessage {
        namespace: b"wetware".to_vec(),
        origin: 0x1122_3344,
        peer_id: peer(1),
        advertisement_port: Some(43_144),
        request_distance: None,
    }
}

fn combined(distance: u8) -> GradualMessage {
    GradualMessage {
        namespace: b"wetware".to_vec(),
        origin: 0x1122_3344,
        peer_id: peer(1),
        advertisement_port: Some(43_144),
        request_distance: Some(distance),
    }
}

#[test]
fn gradual_wire_sizes_round_trip_and_mixed_versions() {
    let full = [
        ("request_full", request(FULL_COVERAGE)),
        ("request_24", request(24)),
        ("advertisement", advertisement()),
        ("combined_full", combined(FULL_COVERAGE)),
        ("combined_24", combined(24)),
    ];
    for (name, message) in &full {
        let compact = encode_compact(message).unwrap();
        let capnp = encode_capnp(message).unwrap();
        println!(
            "GRADUAL_SIZE name={name} compact={} capnp_packed={}",
            compact.len(),
            capnp.len()
        );
        assert_eq!(decode_compact(&compact).unwrap(), *message);
        assert_eq!(decode_capnp(&capnp).unwrap(), *message);
    }

    let old_request = Message::Request {
        namespace: b"wetware".to_vec(),
        origin: 9,
        peer_id: peer(2),
    };
    let old_advertisement = Message::Advertisement {
        namespace: b"wetware".to_vec(),
        origin: 9,
        peer_id: peer(2),
        tcp_port: 43_145,
    };
    let old_capnp_request = survey_engine::encode(Codec::CapnpPacked, &old_request).unwrap();
    let old_capnp_advertisement =
        survey_engine::encode(Codec::CapnpPacked, &old_advertisement).unwrap();
    let mapped = decode_capnp(&old_capnp_request).unwrap();
    assert_eq!(mapped.peer_id, peer(2));
    assert_eq!(mapped.request_distance, Some(FULL_COVERAGE));
    assert_eq!(mapped.advertisement_port, None);
    let mapped = decode_capnp(&old_capnp_advertisement).unwrap();
    assert_eq!(mapped.advertisement_port, Some(43_145));
    assert_eq!(mapped.request_distance, None);

    let old_compact_request = survey_engine::encode(Codec::Compact, &old_request).unwrap();
    let old_compact_advertisement =
        survey_engine::encode(Codec::Compact, &old_advertisement).unwrap();
    assert_eq!(
        decode_compact(&old_compact_request)
            .unwrap()
            .request_distance,
        Some(FULL_COVERAGE)
    );
    assert_eq!(
        decode_compact(&old_compact_advertisement)
            .unwrap()
            .advertisement_port,
        Some(43_145)
    );
    let v2 = encode_compact(&request(24)).unwrap();
    assert!(matches!(
        survey_engine::decode(Codec::Compact, &v2),
        Err(WireError::UnsupportedVersion(2))
    ));

    // Cap'n Proto additive fields keep v1 readers working. An old reader sees
    // combined frames as advertisement-only and ignores gradual distances.
    for (message, expected_advertisement) in [
        (request(24), false),
        (request(FULL_COVERAGE), false),
        (advertisement(), true),
        (combined(24), true),
    ] {
        let bytes = encode_capnp(&message).unwrap();
        let legacy = survey_engine::decode(Codec::CapnpPacked, &bytes).unwrap();
        match legacy {
            Message::Request { peer_id, .. } => {
                assert!(!expected_advertisement);
                assert_eq!(peer_id, peer(1));
            }
            Message::Advertisement {
                peer_id, tcp_port, ..
            } => {
                assert!(expected_advertisement);
                assert_eq!(peer_id, peer(1));
                assert_eq!(tcp_port, 43_144);
            }
        }
    }
}

#[test]
fn gradual_malformed_inputs_are_rejected() {
    for message in [
        GradualMessage {
            namespace: vec![],
            ..request(32)
        },
        GradualMessage {
            peer_id: vec![1],
            ..request(32)
        },
        GradualMessage {
            advertisement_port: Some(0),
            request_distance: None,
            ..request(32)
        },
        GradualMessage {
            advertisement_port: Some(43_144),
            request_distance: Some(33),
            ..advertisement()
        },
        GradualMessage {
            advertisement_port: None,
            request_distance: None,
            ..request(32)
        },
    ] {
        assert!(encode_compact(&message).is_err());
        assert!(encode_capnp(&message).is_err());
    }

    let valid = encode_compact(&combined(24)).unwrap();
    for end in 0..valid.len() {
        assert!(
            decode_compact(&valid[..end]).is_err(),
            "compact prefix {end}"
        );
    }
    let mut trailing = valid.clone();
    trailing.push(0);
    assert_eq!(decode_compact(&trailing).unwrap_err(), WireError::Trailing);
    for (index, value) in [(1, 0), (1, 4), (2, 33)] {
        let mut bad = valid.clone();
        bad[index] = value;
        assert!(decode_compact(&bad).is_err());
    }
    let mut ad_only = encode_compact(&advertisement()).unwrap();
    ad_only[2] = 0;
    assert_eq!(decode_compact(&ad_only).unwrap_err(), WireError::Malformed);
    let mut wrong_version = encode_compact(&combined(24)).unwrap();
    wrong_version[0] = 9;
    assert_eq!(
        decode_compact(&wrong_version).unwrap_err(),
        WireError::UnsupportedVersion(9)
    );

    let capnp_valid = encode_capnp(&combined(24)).unwrap();
    for end in 0..capnp_valid.len() {
        assert!(
            decode_capnp(&capnp_valid[..end]).is_err(),
            "capnp prefix {end}"
        );
    }
    let mut capnp_trailing = capnp_valid.clone();
    capnp_trailing.push(0);
    assert_eq!(
        decode_capnp(&capnp_trailing).unwrap_err(),
        WireError::Trailing
    );
    assert_eq!(
        decode_capnp(&[0; survey_engine::MAX_PACKET_BYTES + 1]).unwrap_err(),
        WireError::TooLarge
    );

    let build = |set: fn(&mut crate::survey_gradual_capnp::packet::Builder<'_>)| {
        let mut builder = capnp::message::Builder::new_default();
        let mut root = builder.init_root::<crate::survey_gradual_capnp::packet::Builder>();
        root.set_version(1);
        root.set_namespace(b"wetware");
        root.set_origin(1);
        set(&mut root);
        let mut bytes = Vec::new();
        capnp::serialize_packed::write_message(&mut bytes, &builder).unwrap();
        bytes
    };
    let bad_distance = build(|root| {
        let mut request = root.reborrow().init_request();
        request.set_peer_id(&peer(1));
        request.set_distance_code(34);
    });
    assert!(decode_capnp(&bad_distance).is_err());
    let bad_request_distance = build(|root| {
        let mut advertisement = root.reborrow().init_advertisement();
        advertisement.set_peer_id(&peer(1));
        advertisement.set_tcp_port(43_144);
        advertisement.set_request_distance_code(34);
    });
    assert!(decode_capnp(&bad_request_distance).is_err());
    let wrong_version = build(|root| {
        root.reborrow().set_version(2);
        let mut request = root.reborrow().init_request();
        request.set_peer_id(&peer(1));
    });
    assert_eq!(
        decode_capnp(&wrong_version).unwrap_err(),
        WireError::UnsupportedVersion(2)
    );
}

#[test]
fn xor_distance_full_coverage_and_monotonic_expansion() {
    assert!(eligible(0, u32::MAX, FULL_COVERAGE));
    assert!(eligible(0x1234_5678, 0x8765_4321, FULL_COVERAGE));
    assert!(eligible(0, 0, 0));
    assert!(!eligible(0, 1, 0));

    for distance in 0..FULL_COVERAGE {
        for xor in [
            0x0000_0000u32,
            0x0000_0001,
            0x0100_0000,
            0x8000_0001,
            0xffff_ffff,
        ] {
            let expected = (xor >> distance) == 0;
            assert_eq!(
                eligible(0, xor, distance),
                expected,
                "d={distance} xor={xor:#x}"
            );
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
fn early_eligibility_preserves_validation_and_combined_semantics() {
    let local_origin = 0;
    let remote_ineligible = 0x0100_0000; // top byte differs; distance 24 ineligible
    let mut ineligible_request = request(24);
    ineligible_request.origin = remote_ineligible;
    let compact = encode_compact(&ineligible_request).unwrap();
    assert_eq!(
        classify_compact_header(&compact, local_origin).unwrap(),
        EarlyDecision::Skip
    );
    // Request-only ineligible drops after the fixed seven-byte header even
    // when the remaining bytes are absent.
    assert_eq!(
        classify_compact_header(&compact[..7], local_origin).unwrap(),
        EarlyDecision::Skip
    );
    assert!(decode_compact(&compact[..7]).is_err());

    let mut eligible_request = request(32);
    eligible_request.origin = remote_ineligible;
    let compact = encode_compact(&eligible_request).unwrap();
    assert_eq!(
        classify_compact_header(&compact, local_origin).unwrap(),
        EarlyDecision::Decode {
            has_advertisement: false,
            request_eligible: true
        }
    );
    // Eligible frames still require complete validation.
    assert!(decode_compact(&compact[..12]).is_err());

    let mut combined_ineligible = combined(24);
    combined_ineligible.origin = remote_ineligible;
    let compact = encode_compact(&combined_ineligible).unwrap();
    assert_eq!(
        classify_compact_header(&compact, local_origin).unwrap(),
        EarlyDecision::Decode {
            has_advertisement: true,
            request_eligible: false
        }
    );
    let decoded = decode_compact(&compact).unwrap();
    assert_eq!(decoded.advertisement_port, Some(43_144));
    assert_eq!(decoded.request_distance, Some(24));
    assert!(decode_compact(&compact[..compact.len() - 1]).is_err());

    let compact_ad = encode_compact(&advertisement()).unwrap();
    assert_eq!(
        classify_compact_header(&compact_ad, local_origin).unwrap(),
        EarlyDecision::Decode {
            has_advertisement: true,
            request_eligible: false
        }
    );
    let legacy = survey_engine::encode(
        Codec::Compact,
        &Message::Request {
            namespace: b"wetware".to_vec(),
            origin: 0,
            peer_id: peer(2),
        },
    )
    .unwrap();
    assert_eq!(
        classify_compact_header(&legacy, local_origin).unwrap(),
        EarlyDecision::Legacy
    );

    // The same semantics hold for the additive Cap'n Proto extension, but
    // packed input is fully unpacked before header fields are read.
    let capnp_request = encode_capnp(&ineligible_request).unwrap();
    assert_eq!(
        classify_capnp_header(&capnp_request, local_origin).unwrap(),
        EarlyDecision::Skip
    );
    let capnp_combined = encode_capnp(&combined_ineligible).unwrap();
    assert_eq!(
        classify_capnp_header(&capnp_combined, local_origin).unwrap(),
        EarlyDecision::Decode {
            has_advertisement: true,
            request_eligible: false
        }
    );
    let decoded = decode_capnp(&capnp_combined).unwrap();
    assert_eq!(decoded.advertisement_port, Some(43_144));
    assert_eq!(decoded.request_distance, Some(24));
    let capnp_ad = encode_capnp(&advertisement()).unwrap();
    assert_eq!(
        classify_capnp_header(&capnp_ad, local_origin).unwrap(),
        EarlyDecision::Decode {
            has_advertisement: true,
            request_eligible: false
        }
    );
}

#[test]
fn early_eligibility_timing_measurements() {
    const ITERATIONS: u32 = 20_000;
    let local_origin = 0;
    let mut remote = request(24);
    remote.origin = 0x0100_0000;

    let compact = encode_compact(&remote).unwrap();
    let capnp = encode_capnp(&remote).unwrap();
    let compact_start = Instant::now();
    for _ in 0..ITERATIONS {
        let input = black_box(compact.as_slice());
        let local = black_box(local_origin);
        black_box(classify_compact_header(input, local).unwrap());
    }
    let compact_early = compact_start.elapsed().as_nanos() / u128::from(ITERATIONS);
    let compact_start = Instant::now();
    for _ in 0..ITERATIONS {
        let input = black_box(compact.as_slice());
        black_box(decode_compact(input).unwrap());
    }
    let compact_full = compact_start.elapsed().as_nanos() / u128::from(ITERATIONS);

    let capnp_start = Instant::now();
    for _ in 0..ITERATIONS {
        let input = black_box(capnp.as_slice());
        let local = black_box(local_origin);
        black_box(classify_capnp_header(input, local).unwrap());
    }
    let capnp_early = capnp_start.elapsed().as_nanos() / u128::from(ITERATIONS);
    let capnp_start = Instant::now();
    for _ in 0..ITERATIONS {
        let input = black_box(capnp.as_slice());
        black_box(decode_capnp(input).unwrap());
    }
    let capnp_full = capnp_start.elapsed().as_nanos() / u128::from(ITERATIONS);

    // Packed Cap'n Proto must unpack the entire frame before reading fields.
    let unpack_start = Instant::now();
    for _ in 0..ITERATIONS {
        let input = black_box(capnp.as_slice());
        let mut input = input;
        let mut options = capnp::message::ReaderOptions::new();
        options.traversal_limit_in_words(Some(64));
        options.nesting_limit(4);
        black_box(capnp::serialize_packed::read_message(&mut input, options).unwrap());
    }
    let capnp_unpack = unpack_start.elapsed().as_nanos() / u128::from(ITERATIONS);
    println!(
        "GRADUAL_ELIGIBILITY compact_early_ns={compact_early} compact_full_ns={compact_full} capnp_early_ns={capnp_early} capnp_full_ns={capnp_full} capnp_unpack_only_ns={capnp_unpack}"
    );
}

#[test]
fn existing_frame_vectors_match_review_accounting() {
    let peer = {
        let mut bytes = vec![1u8; 34];
        bytes[0] = 0x12;
        bytes[1] = 0x20;
        bytes
    };
    let request = Message::Request {
        namespace: b"wetware".to_vec(),
        origin: 0x1122_3344,
        peer_id: peer.clone(),
    };
    let advertisement = Message::Advertisement {
        namespace: b"wetware".to_vec(),
        origin: 0x1122_3344,
        peer_id: peer,
        tcp_port: 43_144,
    };
    let expected = [
        (
            Codec::Compact,
            &request,
            49,
            "01001122334407776574776172652212200101010101010101010101010101010101010101010101010101010101010101",
        ),
        (
            Codec::Compact,
            &advertisement,
            51,
            "01011122334407776574776172652212200101010101010101010101010101010101010101010101010101010101010101a888",
        ),
        (
            Codec::CapnpPacked,
            &request,
            66,
            "100b500102f1014433221111053a4104017f7765747761726531011201ff122001010101010103010101010101010101010101010101010101010101010101030101",
        ),
        (
            Codec::CapnpPacked,
            &advertisement,
            71,
            "100c500102f501014433221111053a510401017f776574776172650388a831011201ff122001010101010103010101010101010101010101010101010101010101010101030101",
        ),
    ];
    for (codec, message, length, hex) in expected {
        let bytes = survey_engine::encode(codec, message).unwrap();
        assert_eq!(bytes.len(), length);
        let actual: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(actual, hex);
    }
}
