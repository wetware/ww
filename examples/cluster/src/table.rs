use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use rpds::{RedBlackTreeMapSync, RedBlackTreeSetSync};

use crate::{Error, Member, View, MAX_ROWS, MAX_TTL, MAX_VIEWS};

pub struct Table {
    shared: Arc<Shared>,
}

#[derive(Clone)]
pub struct Reader {
    shared: Arc<Shared>,
}

struct Shared {
    state: ArcSwap<State>,
    views: Arc<AtomicUsize>,
}

pub struct Transaction<'a> {
    table: &'a mut Table,
    staged: State,
}

#[derive(Clone)]
struct Entry {
    // Views share the payload while each revision keeps its own deadline.
    member: Arc<Member>,
    deadline: Duration,
}

#[derive(Clone)]
pub(crate) struct State {
    pub revision: u64,
    now: Duration,
    peer: RedBlackTreeMapSync<Vec<u8>, Entry>,
    secondary: RedBlackTreeMapSync<SecondaryKey, RedBlackTreeSetSync<Vec<u8>>>,
    expiry: RedBlackTreeSetSync<(Duration, Vec<u8>)>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SecondaryKey {
    Incarnation(u128),
    Hostname(String),
    Metadata(String, String),
}

impl SecondaryKey {
    fn for_member(member: &Member) -> impl Iterator<Item = Self> + '_ {
        std::iter::once(Self::Incarnation(member.incarnation))
            .chain(member.hostname.iter().cloned().map(Self::Hostname))
            .chain(
                member
                    .metadata
                    .iter()
                    .map(|(key, value)| Self::Metadata(key.clone(), value.clone())),
            )
    }
}

impl State {
    pub(crate) fn get(&self, peer: &[u8]) -> Option<&Arc<Member>> {
        self.peer.get(peer).map(|entry| &entry.member)
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = &Arc<Member>> {
        self.peer.iter().map(|(_, entry)| &entry.member)
    }

    pub(crate) fn matching(&self, key: &SecondaryKey) -> impl Iterator<Item = &Arc<Member>> {
        self.secondary
            .get(key)
            .into_iter()
            .flat_map(|peers| peers.iter().map(|peer| &self.peer[peer].member))
    }

    // Only the staged primary entry and expiry keys change during a refresh.
    fn refresh(&mut self, member: &Member, deadline: Duration) -> bool {
        let peer = &member.peer;
        let Some(entry) = self.peer.get(peer) else {
            return false;
        };
        if entry.member.as_ref() != member {
            return false;
        }
        if entry.deadline != deadline {
            self.expiry.remove_mut(&(entry.deadline, peer.clone()));
            self.expiry.insert_mut((deadline, peer.clone()));
            self.peer.get_mut(peer).unwrap().deadline = deadline;
        }
        true
    }

    fn remove(&mut self, peer: &[u8]) -> bool {
        let Some(entry) = self.peer.get(peer).cloned() else {
            return false;
        };

        self.peer.remove_mut(peer);
        self.expiry
            .remove_mut(&(entry.deadline, entry.member.peer.clone()));
        for key in SecondaryKey::for_member(&entry.member) {
            let mut peers = self.secondary[&key].clone();
            peers.remove_mut(peer);
            if peers.is_empty() {
                self.secondary.remove_mut(&key);
            } else {
                self.secondary.insert_mut(key, peers);
            }
        }
        true
    }

    fn insert(&mut self, member: Member, deadline: Duration) {
        let peer = &member.peer;
        self.expiry.insert_mut((deadline, peer.clone()));
        for key in SecondaryKey::for_member(&member) {
            let mut peers = self.secondary.get(&key).cloned().unwrap_or_default();
            peers.insert_mut(peer.clone());
            self.secondary.insert_mut(key, peers);
        }
        let peer = peer.clone();
        let member = Arc::new(member);
        self.peer.insert_mut(peer, Entry { member, deadline });
    }
}

impl Table {
    pub fn new(now: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: ArcSwap::from_pointee(State {
                    revision: 0,
                    now,
                    peer: RedBlackTreeMapSync::new_sync(),
                    secondary: RedBlackTreeMapSync::new_sync(),
                    expiry: RedBlackTreeSetSync::new_sync(),
                }),
                views: Arc::new(AtomicUsize::new(0)),
            }),
        }
    }

    pub fn reader(&self) -> Reader {
        Reader {
            shared: Arc::clone(&self.shared),
        }
    }

    /// The mutable borrow allows one writer. The transaction shares unchanged
    /// tree nodes with the current revision. Dropping it discards staged changes.
    pub fn transaction(&mut self) -> Transaction<'_> {
        let staged = (**self.shared.state.load()).clone();
        Transaction {
            table: self,
            staged,
        }
    }
}

impl Reader {
    /// Acquire the current revision without taking the writer's borrow or
    /// waiting for an open transaction. The View holds a slot until drop.
    pub fn snapshot(&self) -> Result<View, Error> {
        let lease = Lease::acquire(&self.shared.views)?;
        Ok(View::new(self.shared.state.load_full(), lease))
    }
}

impl Transaction<'_> {
    /// Read staged membership for use by the local admission policy.
    pub fn get(&self, peer: &[u8]) -> Option<&Member> {
        self.staged.get(peer).map(Arc::as_ref)
    }

    /// Stage an admitted record. Its deadline is the staged clock plus TTL.
    /// The caller decides whether an update is allowed to refresh TTL.
    pub fn put(&mut self, member: Member, ttl: Duration) -> Result<(), Error> {
        member.validate()?;
        if ttl.is_zero() || ttl > MAX_TTL {
            return Err(Error::InvalidTtl);
        }
        let deadline = self
            .staged
            .now
            .checked_add(ttl)
            .ok_or(Error::DeadlineOverflow)?;
        if self.staged.refresh(&member, deadline) {
            return Ok(());
        }
        if self.staged.peer.size() == MAX_ROWS && self.get(&member.peer).is_none() {
            return Err(Error::TableFull);
        }

        self.staged.remove(&member.peer);
        self.staged.insert(member, deadline);
        Ok(())
    }

    pub fn remove(&mut self, peer: &[u8]) -> bool {
        self.staged.remove(peer)
    }

    /// Stage clock advancement and evict all records with deadline <= now.
    pub fn advance(&mut self, now: Duration) -> Result<usize, Error> {
        if now < self.staged.now {
            return Err(Error::ClockWentBackwards);
        }
        self.staged.now = now;
        let mut removed = 0;
        while let Some((deadline, peer)) = self.staged.expiry.first() {
            if *deadline > now {
                break;
            }
            let peer = peer.clone();
            self.staged.remove(&peer);
            removed += 1;
        }
        Ok(removed)
    }

    /// Publish all staged changes as one revision, including an empty commit.
    pub fn commit(mut self) -> Result<u64, Error> {
        let revision = self
            .staged
            .revision
            .checked_add(1)
            .ok_or(Error::RevisionOverflow)?;
        self.staged.revision = revision;
        self.table.shared.state.store(Arc::new(self.staged));
        Ok(revision)
    }
}

pub(crate) struct Lease {
    slots: Arc<AtomicUsize>,
}

impl Lease {
    fn acquire(slots: &Arc<AtomicUsize>) -> Result<Self, Error> {
        slots
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_VIEWS).then_some(count + 1)
            })
            .map_err(|_| Error::ViewLimit)?;
        Ok(Self {
            slots: Arc::clone(slots),
        })
    }

    pub(crate) fn derive(&self) -> Result<Self, Error> {
        Self::acquire(&self.slots)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.slots.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_shares_payload_and_secondary_indexes_and_preserves_old_deadline() {
        let mut table = Table::new(Duration::ZERO);
        let reader = table.reader();
        let member = Member {
            peer: vec![1],
            incarnation: 1,
            hostname: Some("worker".into()),
            metadata: [("role".into(), "build".into())].into(),
        };
        let mut tx = table.transaction();
        tx.put(member.clone(), Duration::from_secs(5)).unwrap();
        tx.commit().unwrap();
        let before = table.shared.state.load_full();
        let historical = reader.snapshot().unwrap();

        // An identical deadline shares even the primary and expiry roots.
        let mut tx = table.transaction();
        tx.put(member.clone(), Duration::from_secs(5)).unwrap();
        assert!(tx.staged.peer.ptr_eq(&before.peer));
        assert!(tx.staged.expiry.ptr_eq(&before.expiry));
        tx.commit().unwrap();

        let mut tx = table.transaction();
        tx.advance(Duration::from_secs(2)).unwrap();
        tx.put(member.clone(), Duration::from_secs(5)).unwrap();
        assert_eq!(reader.snapshot().unwrap().revision(), 2);
        // Abort the renewal, including its clock advance.
        drop(tx);
        let aborted = table.shared.state.load_full();
        assert_eq!(aborted.now, Duration::ZERO);
        assert!(aborted.expiry.ptr_eq(&before.expiry));

        let mut tx = table.transaction();
        tx.advance(Duration::from_secs(2)).unwrap();
        tx.put(member, Duration::from_secs(5)).unwrap();
        tx.commit().unwrap();
        let renewed = table.shared.state.load_full();
        assert!(Arc::ptr_eq(
            before.get(&[1]).unwrap(),
            renewed.get(&[1]).unwrap()
        ));
        assert!(before.secondary.ptr_eq(&renewed.secondary));
        assert_eq!(
            before.expiry.first(),
            Some(&(Duration::from_secs(5), vec![1]))
        );
        assert_eq!(
            renewed.expiry.first(),
            Some(&(Duration::from_secs(7), vec![1]))
        );

        let mut tx = table.transaction();
        tx.put(
            renewed.get(&[1]).unwrap().as_ref().clone(),
            Duration::from_secs(4),
        )
        .unwrap();
        assert_eq!(tx.advance(Duration::from_secs(5)), Ok(0));
        assert_eq!(tx.advance(Duration::from_secs(6)), Ok(1));
        assert!(tx.staged.expiry.is_empty());
        assert!(tx.staged.secondary.is_empty());
        tx.commit().unwrap();
        assert!(reader.snapshot().unwrap().first().is_none());
        assert_eq!(historical.first().unwrap().hostname(), Some("worker"));
    }

    #[test]
    fn refresh_then_replacement_in_one_transaction_uses_replacement_deadline_and_keys() {
        let mut table = Table::new(Duration::ZERO);
        let mut member = Member {
            peer: vec![1],
            incarnation: 1,
            hostname: None,
            metadata: [("role".into(), "old".into())].into(),
        };
        let mut tx = table.transaction();
        tx.put(member.clone(), Duration::from_secs(4)).unwrap();
        tx.put(member.clone(), Duration::from_secs(8)).unwrap();
        member.incarnation = 2;
        member.metadata.insert("role".into(), "new".into());
        tx.put(member, Duration::from_secs(3)).unwrap();
        tx.commit().unwrap();

        let mut tx = table.transaction();
        assert_eq!(tx.staged.matching(&SecondaryKey::Incarnation(1)).count(), 0);
        assert_eq!(tx.staged.matching(&SecondaryKey::Incarnation(2)).count(), 1);
        assert_eq!(
            tx.staged
                .matching(&SecondaryKey::Metadata("role".into(), "old".into()))
                .count(),
            0
        );
        assert_eq!(
            tx.staged
                .matching(&SecondaryKey::Metadata("role".into(), "new".into()))
                .count(),
            1
        );
        assert_eq!(tx.advance(Duration::from_secs(3)), Ok(1));
        assert!(tx.staged.expiry.is_empty());
        assert_eq!(tx.advance(Duration::from_secs(8)), Ok(0));
    }

    #[test]
    fn revisions_share_unchanged_entry_storage() {
        let mut table = Table::new(Duration::ZERO);
        let mut tx = table.transaction();
        for peer in 1..=16 {
            tx.put(
                Member {
                    peer: vec![peer],
                    incarnation: 1,
                    hostname: None,
                    metadata: Default::default(),
                },
                MAX_TTL,
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let before = table.shared.state.load_full();
        let mut tx = table.transaction();
        assert!(tx.staged.peer.ptr_eq(&before.peer));
        assert!(tx.remove(&[16]));
        tx.commit().unwrap();

        let after = table.shared.state.load_full();
        assert!(!before.peer.ptr_eq(&after.peer));
        assert!(std::ptr::eq(
            before.get(&[1]).unwrap(),
            after.get(&[1]).unwrap()
        ));
        assert!(before.get(&[16]).is_some());
        assert!(after.get(&[16]).is_none());
    }
}
