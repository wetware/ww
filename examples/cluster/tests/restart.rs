use std::collections::BTreeMap;
use std::time::Duration;

use ww_cluster_membership::{Member, Table};

const TTL: Duration = Duration::from_secs(10);

#[derive(Default)]
struct FakeClock(Duration);

impl FakeClock {
    fn tick(&mut self, table: &mut Table, seconds: u64) -> usize {
        self.0 = Duration::from_secs(seconds);
        let mut tx = table.transaction();
        let expired = tx.advance(self.0).unwrap();
        tx.commit().unwrap();
        expired
    }
}

// One peer and an explicitly authorized handoff. This fixture has no policy
// for discovering a reboot or deciding which incarnation to trust after expiry.
#[derive(Default)]
struct AdmissionFixture {
    sequence: Option<u64>,
}

impl AdmissionFixture {
    fn receive(
        &mut self,
        table: &mut Table,
        incarnation: u128,
        sequence: u64,
        replaces: Option<u128>,
    ) -> bool {
        let mut tx = table.transaction();
        if let Some(current) = tx.get(&[1]) {
            let admitted = if current.incarnation == incarnation {
                sequence > self.sequence.unwrap()
            } else {
                replaces == Some(current.incarnation)
            };
            if !admitted {
                return false;
            }
        }
        tx.put(
            Member {
                peer: vec![1],
                incarnation,
                hostname: None,
                metadata: BTreeMap::new(),
            },
            TTL,
        )
        .unwrap();
        tx.commit().unwrap();
        self.sequence = Some(sequence);
        true
    }
}

#[test]
fn authorized_equal_sequence_restart_and_delayed_old_traffic() {
    let mut clock = FakeClock::default();
    let mut table = Table::new(clock.0);
    let reader = table.reader();
    let mut admission = AdmissionFixture::default();

    assert!(admission.receive(&mut table, 1, 7, None));
    let old = reader.snapshot().unwrap();
    assert_eq!(clock.tick(&mut table, 1), 0);
    let revision = reader.snapshot().unwrap().revision();
    assert!(!admission.receive(&mut table, 1, 7, None)); // Duplicate.
    assert!(!admission.receive(&mut table, 1, 6, None)); // Reordered.
    assert_eq!(reader.snapshot().unwrap().revision(), revision);

    assert_eq!(clock.tick(&mut table, 3), 0);
    assert!(admission.receive(&mut table, 2, 7, Some(1))); // Go's strict old > new rejects.
    let rebooted = reader.snapshot().unwrap();
    assert_eq!(rebooted.first().unwrap().incarnation(), Some(2));

    assert_eq!(clock.tick(&mut table, 4), 0);
    let revision = reader.snapshot().unwrap().revision();
    assert!(!admission.receive(&mut table, 1, 6, None)); // Go's strict old > new accepts.
    assert_eq!(reader.snapshot().unwrap().revision(), revision);

    assert_eq!(clock.tick(&mut table, 10), 0); // Original deadline.
    assert_eq!(clock.tick(&mut table, 12), 0);
    assert_eq!(clock.tick(&mut table, 13), 1); // Authorized reboot's deadline.
    assert!(reader.snapshot().unwrap().first().is_none());
    assert_eq!(old.first().unwrap().incarnation(), Some(1));
    assert_eq!(rebooted.first().unwrap().incarnation(), Some(2));
}

#[test]
fn duplicate_and_reordered_updates_leave_the_original_deadline() {
    let mut clock = FakeClock::default();
    let mut table = Table::new(clock.0);
    let mut admission = AdmissionFixture::default();
    assert!(admission.receive(&mut table, 1, 7, None));
    assert_eq!(clock.tick(&mut table, 4), 0);
    assert!(!admission.receive(&mut table, 1, 7, None));
    assert!(!admission.receive(&mut table, 1, 6, None));
    assert_eq!(clock.tick(&mut table, 9), 0);
    assert_eq!(clock.tick(&mut table, 10), 1);
}
