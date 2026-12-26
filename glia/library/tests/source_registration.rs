//! Public-API qualification for deterministic non-module source registration,
//! canonical dense slots, shared validation/limits and A/B isolation.

use glia_library::{
    Dependency, Digest, EvidenceRecord, NonModuleKind, NonModuleSource, ProjectionError,
    RegisteredSource, Snapshot, SnapshotIdentity, SourceFile, SourceId, SourceRegistrationError,
    SourceRegistrationLimits, SourceRegistry, SourceSite, SourceTable, SourceTableLimits,
};
use sha2::{Digest as _, Sha256};

const PROFILE: &str = "synthetic-v1";

fn limits() -> SourceRegistrationLimits {
    SourceRegistrationLimits::new(64, 4096, 65_536, 128)
}

fn table_limits() -> SourceTableLimits {
    SourceTableLimits::new(64, 4096, 65_536)
}

fn identity(root: &str) -> SnapshotIdentity {
    SnapshotIdentity {
        root: root.to_owned(),
        descriptor: format!("descriptor-{root}"),
        inventory: format!("inventory-{root}"),
        profile: PROFILE.to_owned(),
    }
}

fn file(path: &str, bytes: &[u8]) -> SourceFile {
    SourceFile::new(
        path,
        Digest::sha256(Sha256::digest(bytes).into()),
        bytes.to_vec(),
    )
}

fn ordered_snapshot(root: &str) -> Snapshot {
    Snapshot::new(
        identity(root),
        "Prelude",
        vec![
            ("A".into(), vec![file("lib/a.glia", b"let a = B::value\n")]),
            ("B".into(), vec![file("lib/z.glia", b"let value = 1\n")]),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", b"let identity x = x\n")],
            ),
        ],
    )
    .unwrap()
}

fn dependencies() -> [Dependency; 1] {
    [Dependency::new(
        "A",
        "B",
        Some(SourceSite::new("lib/a.glia", 8..16)),
    )]
}

fn non(kind: NonModuleKind, key: &str, bytes: &[u8]) -> NonModuleSource {
    NonModuleSource::new(kind, key, bytes).unwrap()
}

fn fingerprint(registry: &SourceRegistry) -> Vec<(u32, Digest, Vec<u8>)> {
    registry
        .iter()
        .map(|(id, source)| (id.get(), source.digest(), source.bytes().to_vec()))
        .collect()
}

#[test]
fn canonical_registration_assigns_dense_deterministic_slots_and_isolates_foreign_handles() {
    let snapshot = ordered_snapshot("root-order");
    let graph = snapshot.resolve(PROFILE, &dependencies()).unwrap();
    let graph_order: Vec<_> = graph
        .modules()
        .map(|module| (module.name().to_owned(), module.primary_path().to_owned()))
        .collect();
    assert!(graph_order.len() == 3);
    let position = |name: &str| {
        graph_order
            .iter()
            .position(|(module, _)| module == name)
            .unwrap()
    };
    assert!(position("B") < position("A"));

    let snapshot_records = graph.evidence_records(table_limits()).unwrap();
    let snapshot_count = snapshot_records.len();
    let non_modules = vec![
        non(NonModuleKind::CollectionScheme, "z.tsv", b"collection z\n"),
        non(NonModuleKind::Entry, "entry", b"let main () = ()\n"),
        non(NonModuleKind::PinnedScheme, "pinned", b"pinned scheme\n"),
        non(
            NonModuleKind::Prelude,
            "operation-prelude",
            b"operation Prelude::id\n",
        ),
        non(NonModuleKind::CollectionScheme, "A.tsv", b"collection A\n"),
        non(
            NonModuleKind::OrdinaryBootstrap,
            "ordinary",
            b"ordinary bootstrap\n",
        ),
        non(NonModuleKind::CollectionScheme, "a.tsv", b"collection a\n"),
    ];
    let mut shuffled = non_modules.clone();
    shuffled.reverse();
    shuffled.swap(0, 3);

    let registry = SourceRegistry::new(&graph, shuffled, limits()).unwrap();
    let replay = SourceRegistry::new(&graph, non_modules, limits()).unwrap();
    assert_eq!(fingerprint(&registry), fingerprint(&replay));
    assert_eq!(registry.len(), snapshot_count + 7);
    assert_eq!(registry.iter().len(), registry.len());
    assert!(!registry.is_empty());

    let slots: Vec<u32> = registry.iter().map(|(id, _)| id.get()).collect();
    assert_eq!(slots, (0..registry.len() as u32).collect::<Vec<_>>());

    let prefix: Vec<_> = registry
        .iter()
        .take(snapshot_count)
        .map(|(_, source)| match source {
            RegisteredSource::Snapshot(record) => {
                (record.module().to_owned(), record.path().to_owned())
            }
            RegisteredSource::NonModule(_) => panic!("snapshot prefix expected"),
        })
        .collect();
    assert_eq!(prefix, graph_order);
    assert_eq!(
        snapshot_records
            .iter()
            .map(EvidenceRecord::encode_canonical)
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
        registry
            .iter()
            .take(snapshot_count)
            .map(|(_, source)| match source {
                RegisteredSource::Snapshot(record) => record.encode_canonical().unwrap(),
                RegisteredSource::NonModule(_) => unreachable!(),
            })
            .collect::<Vec<_>>()
    );

    let suffix: Vec<_> = registry
        .iter()
        .skip(snapshot_count)
        .map(|(_, source)| match source {
            RegisteredSource::NonModule(source) => (source.kind(), source.key().to_owned()),
            RegisteredSource::Snapshot(_) => panic!("non-module suffix expected"),
        })
        .collect();
    assert_eq!(
        suffix,
        vec![
            (NonModuleKind::Entry, "entry".to_owned()),
            (NonModuleKind::Prelude, "operation-prelude".to_owned()),
            (NonModuleKind::OrdinaryBootstrap, "ordinary".to_owned()),
            (NonModuleKind::PinnedScheme, "pinned".to_owned()),
            (NonModuleKind::CollectionScheme, "A.tsv".to_owned()),
            (NonModuleKind::CollectionScheme, "a.tsv".to_owned()),
            (NonModuleKind::CollectionScheme, "z.tsv".to_owned()),
        ]
    );

    let first_id: SourceId = registry.id(0).unwrap();
    let foreign_id: SourceId = replay.id(0).unwrap();
    assert_eq!(registry.id(0), Some(first_id));
    assert_ne!(first_id, foreign_id);
    assert!(registry.get_slot(0).is_some());
    assert!(registry.get_slot(u32::MAX).is_none());
    assert!(registry.id(u32::MAX).is_none());
    assert!(registry.get(first_id).is_some());
    assert!(replay.get(first_id).is_none());
    assert!(registry.get(foreign_id).is_none());
    assert!(registry.snapshot_record(first_id).is_some());
    assert!(registry.non_module(first_id).is_none());

    let clone = registry.clone();
    assert_eq!(clone.id(0), Some(first_id));
    assert_eq!(clone.get(first_id), registry.get(first_id));
    assert_eq!(clone.get_slot(0), registry.get_slot(0));
    assert!(clone.get(foreign_id).is_none());

    // Existing SourceTable keeps its own namespace: the two handle types reject
    // each other even for equal slot numbers and identical evidence bytes.
    let record = registry.snapshot_record(first_id).unwrap().clone();
    let table = SourceTable::new([(0, record)], table_limits()).unwrap();
    let table_id = table.id(0).unwrap();
    assert_eq!(table_id.get(), 0);
    assert!(registry.get(table_id).is_none());
    assert!(table.get(first_id).is_none());
    assert!(table.record(first_id).is_none());

    let normalized: Vec<_> = registry
        .iter()
        .filter_map(|(id, source)| match source {
            RegisteredSource::NonModule(source) => {
                assert!(registry.non_module(id).is_some());
                assert!(id.get() >= snapshot_count as u32);
                Some((
                    source.kind(),
                    source.key().to_owned(),
                    source.digest(),
                    source.length(),
                ))
            }
            RegisteredSource::Snapshot(_) => None,
        })
        .collect();
    assert_eq!(normalized.len(), 7);
    assert_eq!(
        normalized[4],
        (
            NonModuleKind::CollectionScheme,
            "A.tsv".to_owned(),
            Digest::sha256(Sha256::digest(b"collection A\n").into()),
            b"collection A\n".len(),
        )
    );
}

#[test]
fn namespace_collisions_conflicts_and_invalid_non_module_evidence_are_explicit() {
    let snapshot = Snapshot::new(
        identity("root-collision"),
        "Prelude",
        vec![
            (
                "Leaf".into(),
                vec![file("lib/leaf.glia", b"let value = 1\n")],
            ),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", b"let identity x = x\n")],
            ),
        ],
    )
    .unwrap();
    let graph = snapshot.resolve(PROFILE, &[]).unwrap();
    let colliding = vec![
        non(NonModuleKind::Entry, "Leaf", b"entry leaf\n"),
        non(NonModuleKind::PinnedScheme, "Leaf", b"pinned leaf\n"),
        non(
            NonModuleKind::CollectionScheme,
            "lib/leaf.glia",
            b"scheme leaf path\n",
        ),
        non(NonModuleKind::CollectionScheme, "Scheme", b"upper\n"),
        non(NonModuleKind::CollectionScheme, "scheme", b"lower\n"),
    ];
    let registry = SourceRegistry::new(&graph, colliding, limits()).unwrap();
    assert_eq!(registry.len(), 2 + 5);
    let non_module_keys: Vec<_> = registry
        .iter()
        .filter_map(|(_, source)| match source {
            RegisteredSource::Snapshot(_) => None,
            RegisteredSource::NonModule(source) => Some((source.kind(), source.key().to_owned())),
        })
        .collect();
    assert_eq!(
        non_module_keys,
        vec![
            (NonModuleKind::Entry, "Leaf".to_owned()),
            (NonModuleKind::PinnedScheme, "Leaf".to_owned()),
            (NonModuleKind::CollectionScheme, "Scheme".to_owned()),
            (NonModuleKind::CollectionScheme, "lib/leaf.glia".to_owned()),
            (NonModuleKind::CollectionScheme, "scheme".to_owned()),
        ]
    );

    let duplicate = non(NonModuleKind::Entry, "same", b"same bytes\n");
    let duplicate_error =
        SourceRegistry::new(&graph, [duplicate.clone(), duplicate.clone()], limits()).unwrap_err();
    assert!(matches!(
        duplicate_error,
        SourceRegistrationError::DuplicateSource { kind: NonModuleKind::Entry, ref first, ref second, .. }
            if first == second && first.key == "same" && first.length == duplicate.length()
    ));
    assert_eq!(
        SourceRegistry::new(&graph, [duplicate.clone(), duplicate], limits(),).unwrap_err(),
        duplicate_error
    );
    assert!(duplicate_error.to_string().contains("duplicated"));
    assert!(duplicate_error.to_string().contains("same"));

    let first = non(NonModuleKind::PinnedScheme, "same", b"first bytes\n");
    let second = non(
        NonModuleKind::PinnedScheme,
        "same",
        b"second bytes differ\n",
    );
    let conflict =
        SourceRegistry::new(&graph, [first.clone(), second.clone()], limits()).unwrap_err();
    assert!(matches!(
        conflict,
        SourceRegistrationError::ConflictingSource { kind: NonModuleKind::PinnedScheme, ref first, ref second, .. }
            if first != second && first.key == "same" && second.key == "same"
    ));
    let reversed =
        SourceRegistry::new(&graph, [second.clone(), first.clone()], limits()).unwrap_err();
    assert_eq!(reversed, conflict);
    let message = conflict.to_string();
    assert!(message.contains("conflicting content"), "{message}");
    assert!(message.contains("pinned-scheme"), "{message}");
    assert!(message.contains(&first.origin().to_string()), "{message}");
    assert!(message.contains(&second.origin().to_string()), "{message}");

    for key in ["", "\n", "a\0b", "a\tb", "a\u{7f}b"] {
        assert!(matches!(
            NonModuleSource::new(NonModuleKind::Entry, key, b"source\n"),
            Err(SourceRegistrationError::InvalidKey {
                kind: NonModuleKind::Entry,
                ..
            })
        ));
    }
    assert!(matches!(
        NonModuleSource::new(NonModuleKind::Prelude, "bad", [0xff]),
        Err(SourceRegistrationError::InvalidUtf8 {
            kind: NonModuleKind::Prelude,
            ..
        })
    ));
    let wrong_digest = Digest::sha256([0; 32]);
    assert!(matches!(
        NonModuleSource::from_evidence(
            NonModuleKind::CollectionScheme,
            "scheme",
            wrong_digest,
            b"scheme\n",
        ),
        Err(SourceRegistrationError::DigestMismatch {
            kind: NonModuleKind::CollectionScheme,
            ..
        })
    ));
    let digest = Digest::sha256(Sha256::digest(b"scheme\n").into());
    let verified = NonModuleSource::from_evidence(
        NonModuleKind::CollectionScheme,
        "scheme",
        digest,
        b"scheme\n",
    )
    .unwrap();
    assert_eq!(
        verified.origin(),
        glia_library::NonModuleOrigin {
            kind: NonModuleKind::CollectionScheme,
            key: "scheme".to_owned(),
            digest,
            length: 7,
        }
    );
}

#[test]
fn resource_limits_and_fallible_registration_are_checked_before_output() {
    let snapshot = Snapshot::new(
        identity("root-limits"),
        "Prelude",
        vec![
            (
                "Leaf".into(),
                vec![file("lib/leaf.glia", b"let value = 1\n")],
            ),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", b"let identity x = x\n")],
            ),
        ],
    )
    .unwrap();
    let graph = snapshot.resolve(PROFILE, &[]).unwrap();
    let snapshot_records = graph.evidence_records(table_limits()).unwrap();
    let snapshot_count = snapshot_records.len();
    let snapshot_len: usize = snapshot_records
        .iter()
        .map(|record| record.source().len())
        .sum();
    let snapshot_max = snapshot_records
        .iter()
        .map(|record| record.source().len())
        .max()
        .unwrap();
    let first = non(NonModuleKind::Entry, "entry", b"abc");
    let second = non(NonModuleKind::Prelude, "prelude", b"defgh");
    let max_len = snapshot_max.max(first.length()).max(second.length());
    let max_key = first.key().len().max(second.key().len());
    let total = snapshot_len + first.length() + second.length();
    let total_records = snapshot_count + 2;
    let exact = SourceRegistrationLimits::new(total_records, max_len, total, max_key);
    let registry = SourceRegistry::new(&graph, [first.clone(), second.clone()], exact).unwrap();
    assert_eq!(registry.len(), total_records);

    assert_eq!(
        SourceRegistry::new(
            &graph,
            [first.clone(), second.clone()],
            SourceRegistrationLimits::new(total_records - 1, max_len, total, max_key),
        )
        .unwrap_err(),
        SourceRegistrationError::LimitExceeded {
            field: "records",
            limit: total_records - 1,
            observed: total_records,
        }
    );
    assert_eq!(
        SourceRegistry::new(
            &graph,
            [first.clone(), second.clone()],
            SourceRegistrationLimits::new(1, max_len, total, max_key),
        )
        .unwrap_err(),
        SourceRegistrationError::Projection(Box::new(ProjectionError::LimitExceeded {
            field: "records",
            limit: 1,
            observed: snapshot_count,
        }))
    );
    let long_len = snapshot_max + 1;
    let long = non(NonModuleKind::Entry, "entry", &vec![b'x'; long_len]);
    assert_eq!(
        SourceRegistry::new(
            &graph,
            [long],
            SourceRegistrationLimits::new(
                snapshot_count + 1,
                snapshot_max,
                snapshot_len + long_len,
                max_key,
            ),
        )
        .unwrap_err(),
        SourceRegistrationError::LimitExceeded {
            field: "source bytes",
            limit: snapshot_max,
            observed: long_len,
        }
    );
    assert_eq!(
        SourceRegistry::new(
            &graph,
            [first.clone(), second.clone()],
            SourceRegistrationLimits::new(total_records, max_len, total - 1, max_key),
        )
        .unwrap_err(),
        SourceRegistrationError::LimitExceeded {
            field: "total source bytes",
            limit: total - 1,
            observed: total,
        }
    );
    assert_eq!(
        SourceRegistry::new(
            &graph,
            [first.clone()],
            SourceRegistrationLimits::new(
                snapshot_count + 1,
                max_len,
                snapshot_len + first.length(),
                4,
            ),
        )
        .unwrap_err(),
        SourceRegistrationError::LimitExceeded {
            field: "source key bytes",
            limit: 4,
            observed: 5,
        }
    );
    assert_eq!(
        SourceRegistry::new(
            &graph,
            [first.clone()],
            SourceRegistrationLimits::new(
                snapshot_count + 1,
                max_len,
                snapshot_len + first.length(),
                0,
            ),
        )
        .unwrap_err(),
        SourceRegistrationError::LimitExceeded {
            field: "source key bytes",
            limit: 0,
            observed: 5,
        }
    );
    assert_eq!(
        SourceRegistry::new(
            &graph,
            [first.clone()],
            SourceRegistrationLimits::new(0, max_len, snapshot_len + first.length(), max_key),
        )
        .unwrap_err(),
        SourceRegistrationError::Projection(Box::new(ProjectionError::LimitExceeded {
            field: "records",
            limit: 0,
            observed: 1,
        }))
    );

    struct HugeNonModules {
        lower: usize,
    }
    impl Iterator for HugeNonModules {
        type Item = NonModuleSource;
        fn next(&mut self) -> Option<Self::Item> {
            panic!("source registry must check size hint before iteration");
        }
        fn size_hint(&self) -> (usize, Option<usize>) {
            (self.lower, Some(self.lower))
        }
    }
    assert_eq!(
        SourceRegistry::new(
            &graph,
            HugeNonModules { lower: 3 },
            SourceRegistrationLimits::new(3, max_len, snapshot_len + 3, max_key),
        )
        .unwrap_err(),
        SourceRegistrationError::LimitExceeded {
            field: "records",
            limit: 3,
            observed: snapshot_count.saturating_add(3),
        }
    );
    let allocation = SourceRegistry::new(
        &graph,
        HugeNonModules {
            lower: usize::MAX - snapshot_count,
        },
        SourceRegistrationLimits::new(usize::MAX, usize::MAX, usize::MAX, usize::MAX),
    )
    .unwrap_err();
    assert_eq!(
        allocation,
        SourceRegistrationError::AllocationFailed {
            field: "non-module source registrations",
        }
    );
    assert!(allocation.to_string().contains("allocation failed"));
}

#[test]
fn ab_snapshots_keep_distinct_identity_while_retaining_evidence_and_non_modules() {
    let a = ordered_snapshot("root-ab-a");
    let b = ordered_snapshot("root-ab-b");
    let graph_a = a.resolve(PROFILE, &dependencies()).unwrap();
    let graph_b = b.resolve(PROFILE, &dependencies()).unwrap();
    let entry_a = non(NonModuleKind::Entry, "entry", b"let main () = ()\n");
    let entry_b = non(NonModuleKind::Entry, "entry", b"let main () = ()\n");
    let prelude_a = non(
        NonModuleKind::Prelude,
        "operation-prelude",
        b"operation Prelude::identity\n",
    );
    let prelude_b = non(
        NonModuleKind::Prelude,
        "operation-prelude",
        b"operation Prelude::identity\n",
    );
    let scheme_a = non(
        NonModuleKind::CollectionScheme,
        "collections.schemes.tsv",
        b"List::map\n",
    );
    let scheme_b = non(
        NonModuleKind::CollectionScheme,
        "collections.schemes.tsv",
        b"List::map\n",
    );
    let registry_a =
        SourceRegistry::new(&graph_a, [entry_a.clone(), prelude_a, scheme_a], limits()).unwrap();
    let registry_b =
        SourceRegistry::new(&graph_b, [entry_b, prelude_b, scheme_b], limits()).unwrap();
    assert_eq!(registry_a.len(), registry_b.len());
    assert_eq!(fingerprint(&registry_a), fingerprint(&registry_b));

    let mut canonical_a = Vec::new();
    let mut canonical_b = Vec::new();
    for ((id_a, source_a), (id_b, source_b)) in registry_a.iter().zip(registry_b.iter()) {
        assert_eq!(id_a.get(), id_b.get());
        assert_ne!(id_a, id_b);
        assert!(registry_a.get(id_b).is_none());
        assert!(registry_b.get(id_a).is_none());
        assert_eq!(source_a.digest(), source_b.digest());
        assert_eq!(source_a.bytes(), source_b.bytes());
        match (source_a, source_b) {
            (RegisteredSource::Snapshot(record_a), RegisteredSource::Snapshot(record_b)) => {
                assert_eq!(record_a.module(), record_b.module());
                assert_eq!(record_a.path(), record_b.path());
                assert_eq!(record_a.source(), record_b.source());
                assert_eq!(record_a.digest(), record_b.digest());
                assert_ne!(record_a.identity(), record_b.identity());
                let enc_a = record_a.encode_canonical().unwrap();
                let enc_b = record_b.encode_canonical().unwrap();
                assert_ne!(enc_a, enc_b);
                canonical_a.push(enc_a);
                canonical_b.push(enc_b);
            }
            (RegisteredSource::NonModule(left), RegisteredSource::NonModule(right)) => {
                assert_eq!(left.kind(), right.kind());
                assert_eq!(left.key(), right.key());
                assert_eq!(left.digest(), right.digest());
                assert_eq!(left.bytes(), right.bytes());
            }
            _ => panic!("A/B source variants must align"),
        }
    }
    assert_eq!(canonical_a.len(), 3);
    assert_eq!(canonical_b.len(), 3);
    for encoded in &canonical_a {
        let decoded = EvidenceRecord::decode_canonical(encoded).unwrap();
        assert_eq!(decoded.encode_canonical().unwrap(), *encoded);
    }

    let first_a_id = registry_a.id(0).unwrap();
    let first_b_id = registry_b.id(0).unwrap();
    assert!(registry_a.snapshot_record(first_a_id).is_some());
    assert!(registry_b.snapshot_record(first_b_id).is_some());
    let clone_b = registry_b.clone();
    assert_eq!(clone_b.id(0), Some(first_b_id));
    assert!(clone_b.get(first_a_id).is_none());

    // Owned evidence survives dropping snapshots, graphs and original records.
    drop(graph_a);
    drop(graph_b);
    drop(a);
    drop(b);
    drop(entry_a);
    assert_eq!(
        registry_a
            .snapshot_record(first_a_id)
            .unwrap()
            .identity()
            .root,
        "root-ab-a"
    );
    assert_eq!(
        registry_b
            .snapshot_record(first_b_id)
            .unwrap()
            .identity()
            .root,
        "root-ab-b"
    );
    assert_eq!(
        registry_a.get_slot(3).unwrap().bytes(),
        b"let main () = ()\n"
    );
    assert_eq!(
        registry_b.get_slot(3).unwrap().bytes(),
        b"let main () = ()\n"
    );
}

#[test]
fn limit_failures_are_deterministic_across_input_permutations() {
    let snapshot = Snapshot::new(
        identity("root-permutation-limits"),
        "Prelude",
        vec![
            (
                "Leaf".into(),
                vec![file("lib/leaf.glia", b"let value = 1\n")],
            ),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", b"let identity x = x\n")],
            ),
        ],
    )
    .unwrap();
    let graph = snapshot.resolve(PROFILE, &[]).unwrap();
    let snapshot_records = graph.evidence_records(table_limits()).unwrap();
    let snapshot_len: usize = snapshot_records
        .iter()
        .map(|record| record.source().len())
        .sum();
    let snapshot_max = snapshot_records
        .iter()
        .map(|record| record.source().len())
        .max()
        .unwrap();
    let permutations = [
        [0usize, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];

    let entries = [
        non(NonModuleKind::Entry, "a", b"aaa"),
        non(NonModuleKind::Entry, "b", b"bbbb"),
        non(NonModuleKind::Entry, "c", b"c"),
    ];
    let aggregate_limit = snapshot_len + 5;
    let aggregate_limits = SourceRegistrationLimits::new(8, 32, aggregate_limit, 32);
    for permutation in permutations {
        let input: Vec<_> = permutation
            .iter()
            .map(|&index| entries[index].clone())
            .collect();
        assert_eq!(
            SourceRegistry::new(&graph, input, aggregate_limits).unwrap_err(),
            SourceRegistrationError::LimitExceeded {
                field: "total source bytes",
                limit: aggregate_limit,
                observed: snapshot_len + 7,
            }
        );
    }

    let record_entries = [
        non(NonModuleKind::Entry, "a", &vec![b'x'; snapshot_max + 1]),
        non(NonModuleKind::Entry, "b", &vec![b'y'; snapshot_max + 3]),
    ];
    let record_limits =
        SourceRegistrationLimits::new(8, snapshot_max, snapshot_len + snapshot_max + 4, 32);
    let expected_record = SourceRegistrationError::LimitExceeded {
        field: "source bytes",
        limit: snapshot_max,
        observed: snapshot_max + 1,
    };
    for permutation in [[0usize, 1], [1, 0]] {
        let input: Vec<_> = permutation
            .iter()
            .map(|&index| record_entries[index].clone())
            .collect();
        assert_eq!(
            SourceRegistry::new(&graph, input, record_limits).unwrap_err(),
            expected_record
        );
    }

    let key_entries = [
        non(NonModuleKind::Entry, "aaaa", b"x"),
        non(NonModuleKind::Entry, "bbbbbb", b"y"),
    ];
    let key_limits = SourceRegistrationLimits::new(8, 32, 128, 3);
    let expected_key = SourceRegistrationError::LimitExceeded {
        field: "source key bytes",
        limit: 3,
        observed: 4,
    };
    for permutation in [[0usize, 1], [1, 0]] {
        let input: Vec<_> = permutation
            .iter()
            .map(|&index| key_entries[index].clone())
            .collect();
        assert_eq!(
            SourceRegistry::new(&graph, input, key_limits).unwrap_err(),
            expected_key
        );
    }
}
