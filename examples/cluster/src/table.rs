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

pub(crate) struct Entry {
    pub member: Member,
    deadline: Duration,
}

#[derive(Clone)]
pub(crate) struct State {
    pub revision: u64,
    now: Duration,
    peer: RedBlackTreeMapSync<Vec<u8>, Arc<Entry>>,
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
    pub(crate) fn get(&self, peer: &[u8]) -> Option<&Arc<Entry>> {
        self.peer.get(peer)
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = &Arc<Entry>> {
        self.peer.iter().map(|(_, entry)| entry)
    }

    pub(crate) fn matching(&self, key: &SecondaryKey) -> impl Iterator<Item = &Arc<Entry>> {
        self.secondary
            .get(key)
            .into_iter()
            .flat_map(|peers| peers.iter().map(|peer| &self.peer[peer]))
    }

    fn remove(&mut self, peer: &[u8]) -> bool {
        let Some(entry) = self.get(peer).cloned() else {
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
        self.peer
            .insert_mut(peer.clone(), Arc::new(Entry { member, deadline }));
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
        self.staged.get(peer).map(|entry| &entry.member)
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
