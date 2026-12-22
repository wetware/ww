//! Deterministic workload shared by the native reference and the P3 Cell.

#[cfg(target_arch = "wasm32")]
mod guest;

use std::ops::Bound::{Excluded, Included};
use std::time::Duration;

use ww_cluster_membership::{
    Attribute, Direction, Error, Member, Operation, Predicate, Projection, Table, Test, Value,
    View, MAX_ROWS, MAX_VIEWS,
};

pub const BATCHES: usize = 16;
pub const REPEATS: usize = 16;
const TTL: Duration = Duration::from_secs(60);

// Synthetic, fixed-width peer bytes with a common prefix and numeric suffix.
// The fixture exercises table ordering and never authenticates these keys.
fn peer(id: usize) -> [u8; 38] {
    let mut bytes = [0; 38];
    bytes[36..].copy_from_slice(&(id as u16).to_be_bytes());
    bytes
}

fn member(id: usize) -> Member {
    let rack = (id / 8) % 16;
    Member {
        peer: peer(id).into(),
        incarnation: 1,
        hostname: Some(format!("rack-{rack:02}-node-{id:04}")),
        metadata: [
            ("group".into(), format!("rack-{rack:02}")),
            ("role".into(), format!("worker-{}", id % 4)),
            ("generation".into(), "01".into()),
            ("zone".into(), format!("zone-{}", id % 3)),
        ]
        .into(),
    }
}

fn filter(attribute: Attribute, test: Test) -> Operation {
    Operation::Filter(vec![Predicate { attribute, test }])
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row_id(row: &ww_cluster_membership::Row<'_>) -> u16 {
    u16::from_be_bytes(row.peer()[36..].try_into().unwrap())
}

// Include output order and multiplicity in the native/guest comparison.
fn consume(view: &View) -> u64 {
    view.iter().fold(0_u64, |sum, row| {
        sum.wrapping_mul(65537)
            .wrapping_add(u64::from(row_id(&row)) + 1)
    })
}

fn check_contract(table: &mut Table, rows: usize) {
    let reader = table.reader();
    let before = reader.snapshot().unwrap();
    let mut tx = table.transaction();
    let mut replacement = member(0);
    replacement.incarnation = 2;
    replacement.metadata.insert("role".into(), "changed".into());
    tx.put(replacement, TTL).unwrap();
    assert!(tx.remove(&peer(1)));
    let during = reader.snapshot().unwrap();
    assert_eq!(during.revision(), before.revision());
    assert_eq!(consume(&before), consume(&during));
    let revision = tx.commit().unwrap();
    let after = reader.snapshot().unwrap();
    assert_eq!(after.revision(), revision);
    assert_eq!(after.lookup(&peer(0)).unwrap().incarnation(), 2);
    assert!(after.lookup(&peer(1)).is_none());
    assert_eq!(during.lookup(&peer(0)).unwrap().incarnation(), 1);
    assert!(during.lookup(&peer(1)).is_some());
    let changed = filter(
        Attribute::Metadata("role".into()),
        Test::Equal(text("changed")),
    );
    assert_eq!(
        after
            .derive(std::slice::from_ref(&changed))
            .unwrap()
            .iter()
            .count(),
        1
    );
    assert!(before.derive(&[changed]).unwrap().first().is_none());

    let selected = before
        .derive(&[
            Operation::OrderBy(Attribute::Metadata("role".into()), Direction::Ascending),
            Operation::Limit(5),
            Operation::Reverse,
        ])
        .unwrap();
    assert!(selected
        .iter()
        .map(|row| row_id(&row))
        .eq([16, 12, 8, 4, 0]));
    let projected = selected
        .project(Projection {
            hostname: false,
            metadata_keys: &["role"],
        })
        .unwrap();
    let delegated = projected
        .project(Projection {
            hostname: true,
            metadata_keys: &["role", "zone"],
        })
        .unwrap();
    assert!(delegated
        .iter()
        .map(|row| row_id(&row))
        .eq([0, 4, 8, 12, 16]));
    for row in delegated.iter() {
        assert_eq!(row.incarnation(), 1);
        assert!(row.hostname().is_none());
        assert!(row.metadata().eq([("role", "worker-0")]));
    }
    for hidden in [Attribute::Hostname, Attribute::Metadata("zone".into())] {
        assert!(matches!(
            delegated.derive(&[filter(hidden.clone(), Test::Exists), Operation::Limit(0)]),
            Err(Error::HiddenAttribute)
        ));
        assert!(matches!(
            delegated.derive(&[Operation::OrderBy(hidden, Direction::Ascending)]),
            Err(Error::HiddenAttribute)
        ));
    }
    let restricted = delegated
        .derive(&[filter(
            Attribute::Incarnation,
            Test::Equal(Value::Incarnation(1)),
        )])
        .unwrap();
    assert_eq!(restricted.iter().count(), 5);
    assert!(restricted.lookup(&peer(20)).is_none());
    assert_eq!(before.iter().count(), rows);
}

fn check_limits(table: &mut Table, rows: usize) {
    let reader = table.reader();
    let mut slots: Vec<_> = (0..MAX_VIEWS).map(|_| reader.snapshot().unwrap()).collect();
    assert!(matches!(reader.snapshot(), Err(Error::ViewLimit)));
    assert!(matches!(slots[0].derive(&[]), Err(Error::ViewLimit)));
    slots.pop();
    let view = reader.snapshot().unwrap();
    assert!(matches!(
        view.derive(&[Operation::Limit(MAX_ROWS + 1)]),
        Err(Error::QueryLimit)
    ));
    drop(slots);
    assert!(view.derive(&[Operation::Limit(1)]).is_ok());
    if rows == MAX_ROWS {
        let mut tx = table.transaction();
        assert_eq!(tx.put(member(rows), TTL), Err(Error::TableFull));
        assert!(tx.remove(&peer(0)));
        tx.put(member(rows), TTL).unwrap();
        drop(tx);
        assert_eq!(reader.snapshot().unwrap().iter().count(), rows);
    }
}

/// A checkpoint receives the phase name and a deterministic semantic result.
/// Keep phase boundaries outside the operations being repeated.
pub fn exercise(rows: usize, retain: bool, mut checkpoint: impl FnMut(&str, u64)) {
    assert!(matches!(rows, 32 | 256 | 1024));
    let mut table = Table::new(Duration::ZERO);
    let reader = table.reader();
    let mut history = Vec::with_capacity(BATCHES);
    checkpoint("empty", 0);

    let mut tx = table.transaction();
    for id in 0..rows {
        tx.put(member(id), TTL).unwrap();
    }
    checkpoint("insert", tx.commit().unwrap());
    for tick in 0..BATCHES {
        let snapshot = reader.snapshot().unwrap();
        if retain {
            history.push(snapshot);
        } else {
            drop(snapshot);
        }
        let mut tx = table.transaction();
        assert_eq!(tx.advance(Duration::from_secs(tick as u64 + 1)), Ok(0));
        for id in (tick % 8..rows).step_by(8) {
            tx.put(member(id), TTL).unwrap();
        }
        tx.commit().unwrap();
    }
    checkpoint("refresh", history.len() as u64);

    let current = reader.snapshot().unwrap();
    let prefix = filter(Attribute::Hostname, Test::Prefix(text("rack-01-")));
    let first = filter(
        Attribute::Hostname,
        Test::Prefix(Value::Text(member(0).hostname.unwrap())),
    );
    let last = filter(
        Attribute::Hostname,
        Test::Prefix(Value::Text(member(rows - 1).hostname.unwrap())),
    );
    let indexed = filter(
        Attribute::Metadata("group".into()),
        Test::Equal(text("rack-01")),
    );
    let range = filter(
        Attribute::Hostname,
        Test::Range {
            lower: Included(text("rack-01-")),
            upper: Excluded(text("rack-02-")),
        },
    );
    let cases = [
        ("zero", vec![Operation::Limit(0)]),
        ("limit5", vec![Operation::Limit(5)]),
        ("indexed1", vec![indexed.clone(), Operation::Limit(1)]),
        ("indexed", vec![indexed]),
        ("prefix5", vec![prefix.clone(), Operation::Limit(5)]),
        ("prefix", vec![prefix]),
        ("range", vec![range]),
        ("first1", vec![first, Operation::Limit(1)]),
        ("sparse1", vec![last, Operation::Limit(1)]),
        (
            "sort",
            vec![Operation::OrderBy(
                Attribute::Hostname,
                Direction::Ascending,
            )],
        ),
    ];
    checkpoint("query_setup", current.revision());
    for (name, ops) in &cases {
        let mut checksum = 0_u64;
        for _ in 0..REPEATS {
            checksum = checksum.wrapping_add(consume(&current.derive(ops).unwrap()));
        }
        checkpoint(name, checksum);
    }
    let mut checksum = 0_u64;
    for _ in 0..REPEATS {
        checksum = checksum.wrapping_add(consume(&current));
    }
    checkpoint("iterate", checksum);
    let ordered = current.derive(&cases.last().unwrap().1).unwrap();
    checkpoint("projection_setup", ordered.revision());
    let mut checksum = 0_u64;
    for _ in 0..REPEATS {
        let projected = ordered
            .project(Projection {
                hostname: false,
                metadata_keys: &["role"],
            })
            .unwrap();
        checksum = checksum.wrapping_add(consume(&projected));
    }
    checkpoint("project", checksum);
    drop((ordered, cases, current));
    checkpoint("expiry_setup", 0);
    let mut tx = table.transaction();
    let removed = tx.advance(Duration::from_secs(76)).unwrap();
    tx.commit().unwrap();
    checkpoint("expire", removed as u64);
    assert_eq!(removed, rows);
    assert!(reader.snapshot().unwrap().first().is_none());
    for (index, snapshot) in history.iter().enumerate() {
        assert_eq!(snapshot.revision(), index as u64 + 1);
        assert!(snapshot.iter().map(|row| row_id(&row)).eq(0..rows as u16));
    }
    history.clear();
    checkpoint("released", 0);

    let mut tx = table.transaction();
    for id in 0..rows {
        tx.put(member(id), TTL).unwrap();
    }
    tx.commit().unwrap();
    check_limits(&mut table, rows);
    checkpoint("mixed_setup", 0);
    // Each batch refreshes half the inputs, changes metadata on a quarter
    // and changes process incarnation on the remaining quarter.
    for tick in 0..BATCHES {
        let snapshot = reader.snapshot().unwrap();
        if retain {
            history.push(snapshot);
        } else {
            drop(snapshot);
        }
        let mut tx = table.transaction();
        assert_eq!(tx.advance(Duration::from_secs(77 + tick as u64)), Ok(0));
        for id in (tick % 8..rows).step_by(8) {
            let mut record = member(id);
            let generation = 2 + tick / 8;
            match (id / 8) % 4 {
                0 => {
                    record
                        .metadata
                        .insert("generation".into(), format!("{generation:02}"));
                }
                1 => record.incarnation = generation as u128,
                _ => {}
            }
            tx.put(record, TTL).unwrap();
        }
        tx.commit().unwrap();
    }
    checkpoint("mixed", history.len() as u64);
    if let Some(oldest) = history.first() {
        assert_eq!(oldest.lookup(&peer(8)).unwrap().incarnation(), 1);
        assert!(oldest
            .lookup(&peer(0))
            .unwrap()
            .metadata()
            .any(|pair| pair == ("generation", "01")));
    }
    history.clear();
    checkpoint("mixed_released", 0);
    let latest = reader.snapshot().unwrap();
    assert_eq!(latest.lookup(&peer(8)).unwrap().incarnation(), 3);
    assert!(latest
        .lookup(&peer(0))
        .unwrap()
        .metadata()
        .any(|pair| pair == ("generation", "03")));
    drop(latest);
    drop(history);
    drop((reader, table));
    let mut contract = Table::new(Duration::ZERO);
    let mut tx = contract.transaction();
    for id in 0..32 {
        tx.put(member(id), TTL).unwrap();
    }
    tx.commit().unwrap();
    check_contract(&mut contract, 32);
    drop(contract);
    checkpoint("verified", rows as u64);
}
