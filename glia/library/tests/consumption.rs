//! Independent qualification for snapshot evidence projection and consumer
//! table consumption through the public `glia-library` API.

use glia_library::{
    CanonicalError, Dependency, Digest, DigestAlgorithm, EvidenceRecord, ProjectionError, Snapshot,
    SnapshotError, SnapshotIdentity, SourceEvidence, SourceFile, SourceId, SourceSite, SourceTable,
    SourceTableError, SourceTableLimits,
};
use sha2::{Digest as _, Sha256};

const GOLDEN_1: &str = "676c69612e736f757263652d65766964656e63650000010000000b62616679626569726f6f740000000b62616679626569646573630000000a62616679626569696e760000000c73796e7468657469632d7631000000044c656166000000196c69622f676c69612f7374646c69622f6c6561662e676c696100097368613235362d76310020ccdab916a2664126bae77709d63891fea8e32421e01f33fa9814de8abe9ba3e3000000000000000e6c65742076616c7565203d20310a";

fn limits() -> SourceTableLimits {
    SourceTableLimits::new(32, 4096, 16384)
}

fn identity(root: &str, profile: &str) -> SnapshotIdentity {
    SnapshotIdentity {
        root: root.to_owned(),
        descriptor: format!("descriptor-{root}"),
        inventory: format!("inventory-{root}"),
        profile: profile.to_owned(),
    }
}

fn source_file(path: &str, bytes: &[u8]) -> SourceFile {
    SourceFile::new(
        path,
        Digest::sha256(Sha256::digest(bytes).into()),
        bytes.to_vec(),
    )
}

fn one_file_snapshot(root: &str, modules: &[(&str, &str, &[u8])]) -> Snapshot {
    Snapshot::new(
        identity(root, "synthetic-v1"),
        "Prelude",
        modules
            .iter()
            .map(|(name, path, bytes)| ((*name).to_owned(), vec![source_file(path, bytes)])),
    )
    .unwrap()
}

fn decode_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
        .collect()
}

fn canonical_record(snapshot: &Snapshot, module: &str, path: &str) -> EvidenceRecord {
    let evidence = snapshot.source(module, path).unwrap();
    let record = evidence.to_record().unwrap();
    assert!(record.verify_evidence(&evidence));
    assert_eq!(
        EvidenceRecord::decode_canonical(&record.encode_canonical().unwrap()).unwrap(),
        record
    );
    record
}

#[test]
fn projection_matches_golden_and_table_retains_canonical_evidence() {
    let snapshot = Snapshot::new(
        SnapshotIdentity {
            root: "bafybeiroot".into(),
            descriptor: "bafybeidesc".into(),
            inventory: "bafybeiinv".into(),
            profile: "synthetic-v1".into(),
        },
        "Prelude",
        vec![
            (
                "Leaf".into(),
                vec![source_file("lib/glia/stdlib/leaf.glia", b"let value = 1\n")],
            ),
            (
                "Prelude".into(),
                vec![source_file(
                    "lib/glia/stdlib/prelude.glia",
                    b"let identity x = x\n",
                )],
            ),
        ],
    )
    .unwrap();
    let records = snapshot.evidence_records(limits()).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].module(), "Leaf");
    assert_eq!(records[0].encode_canonical().unwrap(), decode_hex(GOLDEN_1));
    let golden = EvidenceRecord::decode_canonical(&decode_hex(GOLDEN_1)).unwrap();
    assert_eq!(records[0], golden);
    assert!(golden.verify_evidence(
        &snapshot
            .source("Leaf", "lib/glia/stdlib/leaf.glia")
            .unwrap()
    ));
    assert_eq!(golden.digest().spec(), DigestAlgorithm::Sha256V1);
    assert_eq!(golden.digest().identifier(), "sha256-v1");

    let table = SourceTable::new([(5, golden.clone())], limits()).unwrap();
    let id: SourceId = table.id(5).unwrap();
    assert_eq!(id.get(), 5);
    assert_eq!(
        table.record(id).unwrap().encode_canonical().unwrap(),
        decode_hex(GOLDEN_1)
    );
    assert_eq!(table.get(id).unwrap().bytes, b"let value = 1\n");
    let clone = table.clone();
    assert_eq!(clone.id(5), Some(id));
    assert_eq!(clone.id(5).unwrap(), id);
    assert_eq!(clone.get(id).unwrap().identity, golden.identity());
    let foreign = SourceTable::new([(5, golden)], limits()).unwrap();
    let foreign_id = foreign.id(5).unwrap();
    assert_ne!(foreign_id, id);
    assert_eq!(foreign_id.get(), id.get());
    assert!(foreign.get(id).is_none());
    assert!(foreign.record(id).is_none());
    assert!(table.get(foreign_id).is_none());
}

#[test]
fn multiple_snapshots_with_identical_bytes_remain_distinct_and_survive_retirement() {
    let modules: [(&str, &str, &[u8]); 2] = [
        ("Leaf", "lib/leaf.glia", b"let shared = 1\n"),
        ("Prelude", "lib/prelude.glia", b"let identity x = x\n"),
    ];
    let a = one_file_snapshot("root-shared-a", &modules);
    let b = one_file_snapshot("root-shared-b", &modules);
    let records_a = a.evidence_records(limits()).unwrap();
    let records_b = b.evidence_records(limits()).unwrap();
    assert_eq!(records_a.len(), records_b.len());
    for (left, right) in records_a.iter().zip(&records_b) {
        assert_eq!(left.module(), right.module());
        assert_eq!(left.path(), right.path());
        assert_eq!(left.digest(), right.digest());
        assert_eq!(left.source(), right.source());
        assert_ne!(left.identity(), right.identity());
        assert_ne!(left, right);
        assert_ne!(
            left.encode_canonical().unwrap(),
            right.encode_canonical().unwrap()
        );
        assert_eq!(
            EvidenceRecord::decode_canonical(&left.encode_canonical().unwrap()).unwrap(),
            *left
        );
        assert_eq!(
            EvidenceRecord::decode_canonical(&right.encode_canonical().unwrap()).unwrap(),
            *right
        );
    }

    let leaf_a = canonical_record(&a, "Leaf", "lib/leaf.glia");
    let leaf_b = canonical_record(&b, "Leaf", "lib/leaf.glia");
    let table = SourceTable::new([(10, leaf_a.clone()), (2, leaf_b.clone())], limits()).unwrap();
    let id_a = table.id(10).unwrap();
    let id_b = table.id(2).unwrap();
    assert_eq!(
        table.get(id_a).unwrap().bytes,
        table.get(id_b).unwrap().bytes
    );
    assert_eq!(table.get(id_a).unwrap().identity, a.identity());
    assert_eq!(table.get(id_b).unwrap().identity, b.identity());
    let canonical_a = table.record(id_a).unwrap().encode_canonical().unwrap();
    let canonical_b = table.record(id_b).unwrap().encode_canonical().unwrap();
    assert_ne!(canonical_a, canonical_b);

    // Table identity is not serialized: rebinding the exact evidence under a
    // different slot in another table produces identical canonical bytes.
    let rebound = SourceTable::new([(99, leaf_a.clone())], limits()).unwrap();
    let rebound_id = rebound.id(99).unwrap();
    assert_eq!(rebound_id.get(), 99);
    assert_eq!(
        rebound
            .record(rebound_id)
            .unwrap()
            .encode_canonical()
            .unwrap(),
        canonical_a
    );
    assert_eq!(rebound.get_slot(10), None);

    // Retain owned evidence after both snapshots retire/drop.
    drop(a);
    drop(b);
    assert_eq!(table.get(id_a).unwrap().bytes, b"let shared = 1\n");
    assert_eq!(table.get(id_b).unwrap().bytes, b"let shared = 1\n");
    assert_eq!(
        table.record(id_a).unwrap().encode_canonical().unwrap(),
        canonical_a
    );
    assert_eq!(
        table.record(id_b).unwrap().encode_canonical().unwrap(),
        canonical_b
    );
    let clone = table.clone();
    assert_eq!(clone.id(10), Some(id_a));
    assert_eq!(clone.get(id_a).unwrap().identity, leaf_a.identity());
    assert_eq!(clone.get_slot(99), None);

    // Independent tables reject foreign handles even at the same numeric slot.
    let foreign = SourceTable::new([(10, leaf_b.clone())], limits()).unwrap();
    let foreign_id = foreign.id(10).unwrap();
    assert_ne!(foreign_id, id_a);
    assert_eq!(foreign_id.get(), id_a.get());
    assert!(foreign.get(id_a).is_none());
    assert!(foreign.record(id_a).is_none());
    assert!(table.get(foreign_id).is_none());
    assert_eq!(foreign.get_slot(10).unwrap().identity, leaf_b.identity());
}

#[test]
fn projection_order_is_deterministic_for_snapshot_files_and_dependency_graph() {
    let snapshot = Snapshot::new(
        identity("root-order", "synthetic-v1"),
        "Prelude",
        vec![
            (
                "Zulu".into(),
                vec![
                    source_file("lib/a/z.glia", b"z"),
                    source_file("lib/a/b.glia", b"b"),
                ],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", b"let identity x = x\n")],
            ),
            ("Alpha".into(), vec![source_file("lib/z.glia", b"a")]),
        ],
    )
    .unwrap();
    let records = snapshot.evidence_records(limits()).unwrap();
    let order: Vec<_> = records
        .iter()
        .map(|record| (record.module(), record.path()))
        .collect();
    assert_eq!(
        order,
        vec![
            ("Zulu", "lib/a/b.glia"),
            ("Zulu", "lib/a/z.glia"),
            ("Prelude", "lib/prelude.glia"),
            ("Alpha", "lib/z.glia"),
        ]
    );
    assert_eq!(
        snapshot.evidence_records(limits()).unwrap(),
        records,
        "repeated snapshot projection must be deterministic"
    );
    let zulu_paths: Vec<_> = snapshot
        .module("Zulu")
        .unwrap()
        .evidence_records(limits())
        .unwrap()
        .iter()
        .map(|record| record.path().to_owned())
        .collect();
    assert_eq!(zulu_paths, vec!["lib/a/b.glia", "lib/a/z.glia"]);

    let dependent = Snapshot::new(
        identity("root-dependent", "synthetic-v1"),
        "Prelude",
        vec![
            (
                "A".into(),
                vec![source_file("lib/a.glia", b"let x = B::value\n")],
            ),
            (
                "B".into(),
                vec![source_file("lib/z.glia", b"let value = 1\n")],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", b"let identity x = x\n")],
            ),
        ],
    )
    .unwrap();
    let snapshot_order: Vec<_> = dependent
        .evidence_records(limits())
        .unwrap()
        .iter()
        .map(|record| record.module().to_owned())
        .collect();
    assert_eq!(snapshot_order, vec!["A", "Prelude", "B"]);
    let dependencies = [Dependency::new(
        "A",
        "B",
        Some(SourceSite::new("lib/a.glia", 8..16)),
    )];
    let graph = dependent.resolve("synthetic-v1", &dependencies).unwrap();
    let graph_names: Vec<_> = graph.modules().map(|module| module.name()).collect();
    let graph_projection: Vec<_> = graph
        .evidence_records(limits())
        .unwrap()
        .iter()
        .map(|record| record.module().to_owned())
        .collect();
    assert_eq!(graph_projection, graph_names);
    assert_ne!(snapshot_order, graph_projection);
    let position = |name: &str| graph_names.iter().position(|item| *item == name).unwrap();
    assert!(position("B") < position("A"));
}

#[test]
fn capacity_exhaustion_and_fallible_table_allocation_are_explicit() {
    let snapshot = one_file_snapshot(
        "root-limits",
        &[
            ("Leaf", "lib/leaf.glia", b"let value = 1\n"),
            ("Prelude", "lib/prelude.glia", b"let identity x = x\n"),
        ],
    );
    let records = snapshot.evidence_records(limits()).unwrap();
    let max_len = records
        .iter()
        .map(|record| record.source().len())
        .max()
        .unwrap();
    let total: usize = records.iter().map(|record| record.source().len()).sum();
    let exact = SourceTableLimits::new(2, max_len, total);
    assert_eq!(snapshot.evidence_records(exact).unwrap(), records);
    assert_eq!(
        snapshot
            .evidence_records(SourceTableLimits::new(1, max_len, total))
            .unwrap_err(),
        ProjectionError::LimitExceeded {
            field: "records",
            limit: 1,
            observed: 2,
        }
    );
    assert_eq!(
        snapshot
            .evidence_records(SourceTableLimits::new(2, max_len - 1, total))
            .unwrap_err(),
        ProjectionError::LimitExceeded {
            field: "source bytes",
            limit: max_len - 1,
            observed: max_len,
        }
    );
    assert_eq!(
        snapshot
            .evidence_records(SourceTableLimits::new(2, max_len, total - 1))
            .unwrap_err(),
        ProjectionError::LimitExceeded {
            field: "total source bytes",
            limit: total - 1,
            observed: total,
        }
    );
    assert_eq!(
        snapshot
            .evidence_records(SourceTableLimits::new(0, 0, 0))
            .unwrap_err(),
        ProjectionError::LimitExceeded {
            field: "records",
            limit: 0,
            observed: 1,
        }
    );
    let leaf = snapshot.module("Leaf").unwrap();
    assert_eq!(
        leaf.evidence_records(SourceTableLimits::new(0, max_len, total))
            .unwrap_err(),
        ProjectionError::LimitExceeded {
            field: "records",
            limit: 0,
            observed: 1,
        }
    );
    let graph = snapshot.resolve("synthetic-v1", &[]).unwrap();
    assert_eq!(graph.evidence_records(exact).unwrap(), records);
    assert_eq!(
        graph
            .evidence_records(SourceTableLimits::new(1, max_len, total))
            .unwrap_err(),
        ProjectionError::LimitExceeded {
            field: "records",
            limit: 1,
            observed: 2,
        }
    );

    let record = records[0].clone();
    assert_eq!(
        SourceTable::new(
            [(0, record.clone())],
            SourceTableLimits::new(0, max_len, total)
        )
        .unwrap_err(),
        SourceTableError::LimitExceeded {
            field: "records",
            limit: 0,
            observed: 1,
        }
    );
    assert_eq!(
        SourceTable::new([(0, record.clone())], SourceTableLimits::new(1, 0, total)).unwrap_err(),
        SourceTableError::LimitExceeded {
            field: "source bytes",
            limit: 0,
            observed: record.source().len(),
        }
    );
    assert_eq!(
        SourceTable::new([(0, record.clone())], SourceTableLimits::new(1, max_len, 0)).unwrap_err(),
        SourceTableError::LimitExceeded {
            field: "total source bytes",
            limit: 0,
            observed: record.source().len(),
        }
    );
    let too_many = SourceTable::new(
        [(0, record.clone()), (1, records[1].clone())],
        SourceTableLimits::new(1, max_len, total),
    )
    .unwrap_err();
    assert_eq!(
        too_many,
        SourceTableError::LimitExceeded {
            field: "records",
            limit: 1,
            observed: 2,
        }
    );

    struct HugeSizeHint {
        lower: usize,
    }
    impl Iterator for HugeSizeHint {
        type Item = (u32, EvidenceRecord);
        fn next(&mut self) -> Option<Self::Item> {
            panic!("source table must check size hint before iteration");
        }
        fn size_hint(&self) -> (usize, Option<usize>) {
            (self.lower, Some(self.lower))
        }
    }
    assert_eq!(
        SourceTable::new(
            HugeSizeHint { lower: 2 },
            SourceTableLimits::new(1, max_len, total)
        )
        .unwrap_err(),
        SourceTableError::LimitExceeded {
            field: "records",
            limit: 1,
            observed: 2,
        }
    );
    let allocation = SourceTable::new(
        HugeSizeHint { lower: usize::MAX },
        SourceTableLimits::new(usize::MAX, usize::MAX, usize::MAX),
    )
    .unwrap_err();
    assert_eq!(
        allocation,
        SourceTableError::AllocationFailed {
            field: "source table entries",
        }
    );
    assert!(allocation.to_string().contains("allocation failed"));
}

#[test]
fn malformed_evidence_and_canonical_record_controls_fail_closed() {
    let golden = decode_hex(GOLDEN_1);
    let mut wrong_domain = golden.clone();
    wrong_domain[0] ^= 1;
    assert_eq!(
        EvidenceRecord::decode_canonical(&wrong_domain),
        Err(CanonicalError::WrongDomain)
    );
    let mut truncated = golden.clone();
    truncated.pop();
    assert_eq!(
        EvidenceRecord::decode_canonical(&truncated),
        Err(CanonicalError::Truncated)
    );
    let mut trailing = golden.clone();
    trailing.push(0);
    assert_eq!(
        EvidenceRecord::decode_canonical(&trailing),
        Err(CanonicalError::TrailingBytes)
    );
    let source_start = golden.len() - "let value = 1\n".len();
    let mut tampered_source = golden.clone();
    tampered_source[source_start + 12] = b'2';
    assert_eq!(
        EvidenceRecord::decode_canonical(&tampered_source),
        Err(CanonicalError::DigestMismatch {
            specification: "sha256-v1".into(),
        })
    );
    let mut invalid_utf8 = golden.clone();
    invalid_utf8[source_start] = 0xff;
    assert_eq!(
        EvidenceRecord::decode_canonical(&invalid_utf8),
        Err(CanonicalError::InvalidUtf8 {
            field: "source bytes",
        })
    );

    let snapshot = one_file_snapshot(
        "root-malformed",
        &[
            ("Leaf", "lib/leaf.glia", b"let value = 1\n"),
            ("Prelude", "lib/prelude.glia", b"let identity x = x\n"),
        ],
    );
    let identity = snapshot.identity().clone();
    let malformed = SourceEvidence {
        identity: &identity,
        module: "Leaf",
        path: "lib/leaf.glia",
        digest: Digest::sha256([0; 32]),
        bytes: b"let value = 1\n",
    };
    assert_eq!(
        EvidenceRecord::from_evidence(&malformed),
        Err(CanonicalError::DigestMismatch {
            specification: "sha256-v1".into(),
        })
    );
    assert_eq!(
        Snapshot::new(
            identity.clone(),
            "Prelude",
            vec![(
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", b"\xff")]
            )],
        ),
        Err(SnapshotError::InvalidUtf8 {
            module: "Prelude".into(),
            path: "lib/prelude.glia".into(),
        })
    );
    let bad_digest = SourceFile::new(
        "lib/prelude.glia",
        Digest::sha256([0; 32]),
        b"let identity x = x\n".to_vec(),
    );
    assert_eq!(
        Snapshot::new(
            identity,
            "Prelude",
            vec![("Prelude".into(), vec![bad_digest])],
        ),
        Err(SnapshotError::DigestMismatch {
            module: "Prelude".into(),
            path: "lib/prelude.glia".into(),
        })
    );

    let empty_identity = Snapshot::new(
        SnapshotIdentity {
            root: String::new(),
            descriptor: "descriptor".into(),
            inventory: "inventory".into(),
            profile: "synthetic-v1".into(),
        },
        "Prelude",
        vec![(
            "Prelude".into(),
            vec![source_file("lib/prelude.glia", b"let identity x = x\n")],
        )],
    )
    .unwrap();
    assert_eq!(
        empty_identity.evidence_records(limits()).unwrap_err(),
        ProjectionError::Canonical(CanonicalError::InvalidSnapshotField { field: "root" })
    );
}
