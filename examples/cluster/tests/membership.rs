use std::ops::Bound::{Excluded, Included, Unbounded};
use std::thread;
use std::time::Duration;

use ww_cluster_membership::{
    Attribute, Direction, Error, Member, Operation, Predicate, Projection, Table, Test, Value,
    View, MAX_PREDICATES, MAX_ROWS, MAX_STAGES, MAX_TTL, MAX_VIEWS,
};

fn member(peer: u8, incarnation: u128, hostname: &str, tier: &str) -> Member {
    Member {
        peer: vec![peer],
        incarnation,
        hostname: Some(hostname.into()),
        metadata: [
            ("tier".into(), tier.into()),
            ("secret".into(), "token".into()),
        ]
        .into(),
    }
}

fn table_with(members: impl IntoIterator<Item = Member>) -> Table {
    let mut table = Table::new(Duration::ZERO);
    let mut tx = table.transaction();
    for member in members {
        tx.put(member, MAX_TTL).unwrap();
    }
    tx.commit().unwrap();
    table
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn predicate(attribute: Attribute, test: Test) -> Predicate {
    Predicate { attribute, test }
}

fn peers(view: &View) -> Vec<u8> {
    view.iter().map(|row| row.peer()[0]).collect()
}

fn equal_peers(view: &View, attribute: Attribute, value: Value) -> Vec<u8> {
    peers(
        &view
            .derive(&[Operation::Filter(vec![predicate(
                attribute,
                Test::Equal(value),
            )])])
            .unwrap(),
    )
}

#[test]
fn readers_see_a_complete_revision_during_write_commit_and_expiry() {
    let mut table = table_with([member(1, 10, "old", "old"), member(2, 20, "shared", "new")]);
    let reader = table.reader();
    let mut tx = table.transaction();
    tx.put(member(1, 20, "shared", "new"), Duration::from_secs(5))
        .unwrap();
    tx.put(member(3, 30, "other", "new"), MAX_TTL).unwrap();

    let old = thread::spawn(move || {
        let view = reader.snapshot().unwrap();
        assert_eq!(peers(&view), [1, 2]);
        assert_eq!(view.lookup(&[1]).unwrap().hostname(), Some("old"));
        assert_eq!(equal_peers(&view, Attribute::Hostname, text("old")), [1]);
        view
    })
    .join()
    .unwrap();

    assert_eq!(tx.commit(), Ok(2));
    let fresh = table.reader().snapshot().unwrap();
    assert_eq!(old.revision(), 1);
    assert_eq!(fresh.revision(), 2);
    assert_eq!(peers(&fresh), [1, 2, 3]);

    for (attribute, before, after, current) in [
        (
            Attribute::Incarnation,
            Value::Incarnation(10),
            Value::Incarnation(20),
            vec![1, 2],
        ),
        (Attribute::Hostname, text("old"), text("shared"), vec![1, 2]),
        (
            Attribute::Metadata("tier".into()),
            text("old"),
            text("new"),
            vec![1, 2, 3],
        ),
    ] {
        assert_eq!(equal_peers(&old, attribute.clone(), before.clone()), [1]);
        assert_eq!(equal_peers(&old, attribute.clone(), after.clone()), [2]);
        assert!(equal_peers(&fresh, attribute.clone(), before).is_empty());
        assert_eq!(equal_peers(&fresh, attribute, after), current);
    }

    let mut expiry = table.transaction();
    assert_eq!(expiry.advance(Duration::from_secs(5)), Ok(1));
    assert!(expiry.get(&[1]).is_none());
    expiry.commit().unwrap();
    let expired = table.reader().snapshot().unwrap();
    assert_eq!(peers(&expired), [2, 3]);
    assert_eq!(
        equal_peers(&expired, Attribute::Hostname, text("shared")),
        [2]
    );
    assert_eq!(
        equal_peers(&expired, Attribute::Incarnation, Value::Incarnation(20)),
        [2]
    );
    assert_eq!(
        equal_peers(&expired, Attribute::Metadata("tier".into()), text("new")),
        [2, 3]
    );
    assert_eq!(peers(&fresh), [1, 2, 3]);
    assert_eq!(peers(&old), [1, 2]);
}

#[test]
fn dropping_a_transaction_discards_record_index_and_clock_changes() {
    let mut table = table_with([member(1, 10, "old", "old")]);
    {
        let mut tx = table.transaction();
        assert_eq!(tx.advance(MAX_TTL), Ok(1));
        tx.put(member(1, 11, "changed", "changed"), MAX_TTL)
            .unwrap();
        assert_eq!(tx.get(&[1]).unwrap().incarnation, 11);
    }
    let view = table.reader().snapshot().unwrap();
    assert_eq!(view.revision(), 1);
    assert_eq!(view.lookup(&[1]).unwrap().incarnation(), 10);
    assert!(equal_peers(&view, Attribute::Hostname, text("changed")).is_empty());
    assert_eq!(table.transaction().advance(Duration::ZERO), Ok(0));
}

#[test]
fn query_operations_apply_left_to_right_and_keep_stable_ties() {
    let mut without_hostname = member(8, 8, "", "worker");
    without_hostname.hostname = None;
    without_hostname.metadata.remove("secret");
    let table = table_with([
        member(7, 7, "rack-b", "worker"),
        member(6, 6, "rack-d", "worker"),
        member(5, 5, "rack-a", "worker"),
        member(4, 4, "rack-b", "worker"),
        member(3, 3, "rack-a", "worker"),
        member(2, 2, "rack-b", "worker"),
        member(1, 1, "rack-a", "control"),
        without_hostname,
    ]);
    let base = table.reader().snapshot().unwrap();
    assert_eq!(peers(&base), [1, 2, 3, 4, 5, 6, 7, 8]);
    let filter = Operation::Filter(vec![
        predicate(
            Attribute::Metadata("tier".into()),
            Test::Equal(text("worker")),
        ),
        predicate(Attribute::Hostname, Test::Prefix(text("rack-"))),
        predicate(
            Attribute::Hostname,
            Test::Range {
                lower: Included(text("rack-a")),
                upper: Excluded(text("rack-c")),
            },
        ),
        predicate(Attribute::Metadata("secret".into()), Test::Exists),
    ]);
    let sort = Operation::OrderBy(Attribute::Hostname, Direction::Ascending);
    let limit = Operation::Limit(5);
    let result = base
        .derive(&[filter.clone(), sort.clone(), limit.clone()])
        .unwrap();
    assert_eq!(peers(&result), [3, 5, 2, 4, 7]);
    assert_eq!(result.first().unwrap().peer(), [3]);
    assert_eq!(result.lookup(&[7]).unwrap().peer(), [7]);
    assert!(result.lookup(&[6]).is_none());
    assert_eq!(
        peers(&result.derive(&[Operation::Reverse]).unwrap()),
        [7, 4, 2, 5, 3]
    );

    assert_eq!(
        peers(&base.derive(&[limit, filter, sort]).unwrap()),
        [3, 5, 2, 4]
    );
    assert_eq!(
        peers(
            &base
                .derive(&[Operation::OrderBy(
                    Attribute::Hostname,
                    Direction::Descending
                ),])
                .unwrap()
        ),
        [6, 2, 4, 7, 1, 3, 5, 8]
    );
    let open_range = Operation::Filter(vec![predicate(
        Attribute::Hostname,
        Test::Range {
            lower: Excluded(text("rack-b")),
            upper: Unbounded,
        },
    )]);
    assert_eq!(peers(&base.derive(&[open_range]).unwrap()), [6]);
    assert_eq!(
        equal_peers(&base, Attribute::Peer, Value::Peer(vec![4])),
        [4]
    );
    assert!(base
        .derive(&[Operation::Limit(0)])
        .unwrap()
        .first()
        .is_none());
}

#[test]
fn projection_cannot_restore_fields_or_expand_the_row_set() {
    let table = table_with([
        member(1, 1, "z", "worker"),
        member(2, 2, "b", "worker"),
        member(3, 3, "a", "control"),
    ]);
    let base = table.reader().snapshot().unwrap();
    let restricted = base
        .derive(&[
            Operation::OrderBy(Attribute::Hostname, Direction::Ascending),
            Operation::Limit(2),
        ])
        .unwrap();
    assert_eq!(peers(&restricted), [3, 2]);

    let projected = restricted
        .project(Projection {
            hostname: false,
            metadata_keys: &["tier"],
        })
        .unwrap();
    assert_eq!(peers(&projected), [2, 3]);
    assert_eq!(projected.revision(), base.revision());
    assert!(projected.lookup(&[1]).is_none());

    let projected_again = projected
        .project(Projection {
            hostname: true,
            metadata_keys: &["tier", "secret"],
        })
        .unwrap();
    for row in projected_again.iter().chain(projected_again.lookup(&[2])) {
        assert!(row.hostname().is_none());
        assert_eq!(row.incarnation(), u128::from(row.peer()[0]));
        assert_eq!(
            row.metadata().map(|(key, _)| key).collect::<Vec<_>>(),
            ["tier"]
        );
    }

    for attribute in [Attribute::Hostname, Attribute::Metadata("secret".into())] {
        assert!(matches!(
            projected_again.derive(&[
                Operation::Limit(0),
                Operation::Filter(vec![predicate(attribute.clone(), Test::Exists)]),
            ]),
            Err(Error::HiddenAttribute)
        ));
        assert!(matches!(
            projected_again.derive(&[Operation::OrderBy(attribute, Direction::Ascending),]),
            Err(Error::HiddenAttribute)
        ));
    }

    assert_eq!(
        equal_peers(
            &projected_again,
            Attribute::Incarnation,
            Value::Incarnation(2)
        ),
        [2],
    );
    assert!(equal_peers(
        &projected_again,
        Attribute::Incarnation,
        Value::Incarnation(1)
    )
    .is_empty());
    assert_eq!(
        peers(
            &projected_again
                .derive(&[Operation::OrderBy(
                    Attribute::Incarnation,
                    Direction::Descending
                ),])
                .unwrap()
        ),
        [3, 2],
    );

    // The full index contains peer 1. The projected relation does not.
    assert_eq!(
        equal_peers(
            &projected_again,
            Attribute::Metadata("tier".into()),
            text("worker")
        ),
        [2]
    );
}

#[test]
fn view_slots_bound_snapshots_and_derivations_across_revisions() {
    let mut table = table_with([member(1, 1, "a", "worker")]);
    let reader = table.reader();
    let base = reader.snapshot().unwrap();
    let retained: Vec<_> = (1..MAX_VIEWS)
        .map(|_| {
            table.transaction().commit().unwrap();
            reader.snapshot().unwrap()
        })
        .collect();
    assert!(matches!(reader.snapshot(), Err(Error::ViewLimit)));
    assert!(matches!(
        base.derive(&[Operation::Limit(1)]),
        Err(Error::ViewLimit)
    ));

    drop(retained);
    let derived = base.derive(&[Operation::Limit(1)]).unwrap();
    drop(base);
    assert_eq!(derived.revision(), 1);
    assert_eq!(peers(&derived), [1]);
    assert_eq!(reader.snapshot().unwrap().revision(), MAX_VIEWS as u64);
}

#[test]
fn input_and_query_bounds_reject_before_changing_state() {
    let mut table = table_with([]);
    let mut tx = table.transaction();
    for index in 0..MAX_ROWS {
        let mut row = member(1, 1, "a", "worker");
        row.peer = index.to_be_bytes().into();
        tx.put(row, MAX_TTL).unwrap();
    }
    assert_eq!(
        tx.put(member(1, 1, "a", "worker"), MAX_TTL),
        Err(Error::TableFull)
    );
    let mut replacement = member(1, 1, "a", "worker");
    replacement.peer = 0usize.to_be_bytes().into();
    assert_eq!(
        tx.put(replacement.clone(), Duration::ZERO),
        Err(Error::InvalidTtl)
    );
    assert_eq!(
        tx.put(replacement.clone(), MAX_TTL + Duration::from_secs(1)),
        Err(Error::InvalidTtl)
    );
    assert_eq!(tx.put(replacement.clone(), MAX_TTL), Ok(()));
    replacement.hostname = Some("x".repeat(256));
    assert_eq!(tx.put(replacement, MAX_TTL), Err(Error::InvalidRecord));
    tx.commit().unwrap();

    let view = table.reader().snapshot().unwrap();
    assert_eq!(view.iter().count(), MAX_ROWS);
    assert_eq!(view.first().unwrap().hostname(), Some("a"));
    assert!(matches!(
        view.derive(&[Operation::Limit(MAX_ROWS + 1)]),
        Err(Error::QueryLimit)
    ));
    assert!(matches!(
        view.derive(&vec![Operation::Reverse; MAX_STAGES + 1]),
        Err(Error::QueryLimit)
    ));
    assert!(matches!(
        view.derive(&[Operation::Filter(vec![
            predicate(
                Attribute::Peer,
                Test::Exists
            );
            MAX_PREDICATES + 1
        ])]),
        Err(Error::QueryLimit)
    ));
    assert!(matches!(
        view.derive(&[Operation::Filter(vec![predicate(
            Attribute::Incarnation,
            Test::Equal(text("1"))
        )]),]),
        Err(Error::InvalidPredicate)
    ));

    let mut end_of_clock = Table::new(Duration::MAX);
    let mut tx = end_of_clock.transaction();
    assert_eq!(tx.advance(Duration::ZERO), Err(Error::ClockWentBackwards));
    assert_eq!(
        tx.put(member(1, 1, "", ""), MAX_TTL),
        Err(Error::DeadlineOverflow)
    );
}

#[test]
fn leading_limits_match_eager_relational_evaluation() {
    let rows = (1..=12).map(|peer| {
        let tier = if peer == 8 || peer == 11 {
            "worker"
        } else {
            "control"
        };
        member(
            peer,
            u128::from(peer),
            if peer % 2 == 0 { "even" } else { "odd" },
            tier,
        )
    });
    let mut table = table_with(rows);
    let base = table.reader().snapshot().unwrap();
    let reversed = base
        .derive(&[Operation::Reverse, Operation::Limit(10)])
        .unwrap();
    let projected = reversed
        .project(Projection {
            hostname: false,
            metadata_keys: &["tier"],
        })
        .unwrap();

    // Replace a row after the views are acquired. Every query must stay on the
    // old revision, even when it can answer from a secondary index.
    let mut update = table.transaction();
    update
        .put(member(8, 99, "odd", "control"), MAX_TTL)
        .unwrap();
    update.commit().unwrap();

    let tier = Attribute::Metadata("tier".into());
    let sparse = predicate(tier.clone(), Test::Prefix(text("work")));
    let filters = [
        vec![],
        vec![predicate(tier.clone(), Test::Equal(text("control")))],
        vec![sparse.clone()],
        vec![
            predicate(
                Attribute::Incarnation,
                Test::Range {
                    lower: Included(Value::Incarnation(11)),
                    upper: Unbounded,
                },
            ),
            sparse,
        ],
        vec![predicate(tier, Test::Equal(text("missing")))],
    ];

    for view in [&base, &reversed, &projected] {
        for filter in &filters {
            for limit in [0, 1, 2, 5, MAX_ROWS] {
                for mut operations in [
                    vec![Operation::Limit(limit), Operation::Filter(filter.clone())],
                    vec![Operation::Filter(filter.clone()), Operation::Limit(limit)],
                    vec![
                        Operation::OrderBy(Attribute::Incarnation, Direction::Descending),
                        Operation::Filter(filter.clone()),
                        Operation::Limit(limit),
                    ],
                    vec![
                        Operation::Reverse,
                        Operation::Filter(filter.clone()),
                        Operation::Limit(limit),
                    ],
                ] {
                    operations.push(Operation::Reverse);
                    let actual = view.derive(&operations).unwrap();

                    // Two identity filters force the original eager collection
                    // and left-to-right evaluator without changing rows or order.
                    let mut reference_ops = vec![Operation::Filter(vec![]); 2];
                    reference_ops.extend(operations);
                    let expected = view.derive(&reference_ops).unwrap();

                    assert_eq!(peers(&actual), peers(&expected), "{reference_ops:?}");
                    assert_eq!(actual.revision(), base.revision());
                    if let Some(row) = actual.lookup(&[8]) {
                        assert_eq!(row.incarnation(), 8);
                    }
                }
            }
        }
    }

    let workers = Operation::Filter(vec![predicate(
        Attribute::Metadata("tier".into()),
        Test::Equal(text("worker")),
    )]);
    assert!(peers(
        &base
            .derive(&[Operation::Limit(1), workers.clone()])
            .unwrap()
    )
    .is_empty());
    assert_eq!(
        peers(&base.derive(&[workers, Operation::Limit(1)]).unwrap()),
        [8]
    );
    assert!(matches!(
        projected.derive(&[
            Operation::Filter(vec![predicate(Attribute::Hostname, Test::Exists)]),
            Operation::Limit(0),
        ]),
        Err(Error::HiddenAttribute)
    ));
}
