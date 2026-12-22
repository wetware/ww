use std::collections::BTreeSet;
use std::ops::Bound;
use std::sync::Arc;

use crate::table::{Entry, Lease, SecondaryKey, State};
use crate::{
    valid_metadata_key, Error, Member, MAX_HOST_BYTES, MAX_METADATA, MAX_PEER_BYTES,
    MAX_PREDICATES, MAX_ROWS, MAX_STAGES, MAX_VALUE_BYTES,
};

/// An immutable relation at one revision. The default order is lexicographic
/// peer byte order. Derived Views retain the same revision and consume a view slot.
pub struct View {
    state: Arc<State>,
    selected: Option<Vec<Arc<Entry>>>,
    visibility: Visibility,
    lease: Lease,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attribute {
    Peer,
    Incarnation,
    Hostname,
    Metadata(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Peer(Vec<u8>),
    Incarnation(u128),
    Text(String),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Scalar<'a> {
    Peer(&'a [u8]),
    Incarnation(u128),
    Text(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Predicate {
    pub attribute: Attribute,
    pub test: Test,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Test {
    Equal(Value),
    Prefix(Value),
    Range {
        lower: Bound<Value>,
        upper: Bound<Value>,
    },
    Exists,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Ascending,
    Descending,
}

/// Operations execute from left to right. Filter combines its predicates by
/// conjunction. OrderBy is stable and places missing values last in either
/// direction. Limit takes a prefix of the current order. Reverse reverses the
/// entire current order, including ties.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Filter(Vec<Predicate>),
    OrderBy(Attribute, Direction),
    Limit(usize),
    Reverse,
}

/// Projection always exposes peer identity and process incarnation.
/// Hostname and metadata access can only narrow from the input View.
pub struct Projection<'a> {
    pub hostname: bool,
    pub metadata_keys: &'a [&'a str],
}

#[derive(Clone)]
enum Visibility {
    Full,
    Projected {
        hostname: bool,
        metadata: BTreeSet<String>,
    },
}

/// A borrowed result. Field access respects the View's projection.
pub struct Row<'a> {
    member: &'a Member,
    visibility: &'a Visibility,
}

impl Attribute {
    fn read<'a>(&self, member: &'a Member) -> Option<Scalar<'a>> {
        match self {
            Self::Peer => Some(Scalar::Peer(&member.peer)),
            Self::Incarnation => Some(Scalar::Incarnation(member.incarnation)),
            Self::Hostname => member.hostname.as_deref().map(Scalar::Text),
            Self::Metadata(key) => member.metadata.get(key).map(|value| Scalar::Text(value)),
        }
    }

    fn accepts(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Peer, Value::Peer(peer)) => peer.len() <= MAX_PEER_BYTES,
            (Self::Incarnation, Value::Incarnation(_)) => true,
            (Self::Hostname, Value::Text(text)) => text.len() <= MAX_HOST_BYTES,
            (Self::Metadata(_), Value::Text(text)) => text.len() <= MAX_VALUE_BYTES,
            _ => false,
        }
    }
}

impl Value {
    fn scalar(&self) -> Scalar<'_> {
        match self {
            Self::Peer(peer) => Scalar::Peer(peer),
            Self::Incarnation(incarnation) => Scalar::Incarnation(*incarnation),
            Self::Text(text) => Scalar::Text(text),
        }
    }
}

impl Predicate {
    fn validate(&self, visibility: &Visibility) -> Result<(), Error> {
        visibility.validate(&self.attribute)?;
        let valid = match &self.test {
            Test::Exists => true,
            Test::Equal(value) => self.attribute.accepts(value),
            Test::Prefix(value) => {
                self.attribute != Attribute::Incarnation && self.attribute.accepts(value)
            }
            Test::Range { lower, upper } => [lower, upper].into_iter().all(|bound| match bound {
                Bound::Included(value) | Bound::Excluded(value) => self.attribute.accepts(value),
                Bound::Unbounded => true,
            }),
        };
        if !valid {
            return Err(Error::InvalidPredicate);
        }
        Ok(())
    }

    fn matches(&self, member: &Member) -> bool {
        let Some(actual) = self.attribute.read(member) else {
            return false;
        };

        match &self.test {
            Test::Equal(value) => actual == value.scalar(),
            Test::Prefix(value) => match (actual, value.scalar()) {
                (Scalar::Peer(peer), Scalar::Peer(prefix)) => peer.starts_with(prefix),
                (Scalar::Text(text), Scalar::Text(prefix)) => text.starts_with(prefix),
                _ => false,
            },
            Test::Range { lower, upper } => {
                let lower = match lower {
                    Bound::Included(value) => actual >= value.scalar(),
                    Bound::Excluded(value) => actual > value.scalar(),
                    Bound::Unbounded => true,
                };
                let upper = match upper {
                    Bound::Included(value) => actual <= value.scalar(),
                    Bound::Excluded(value) => actual < value.scalar(),
                    Bound::Unbounded => true,
                };
                lower && upper
            }
            Test::Exists => true,
        }
    }

    fn secondary_key(&self) -> Option<SecondaryKey> {
        match (&self.attribute, &self.test) {
            (Attribute::Incarnation, Test::Equal(Value::Incarnation(value))) => {
                Some(SecondaryKey::Incarnation(*value))
            }
            (Attribute::Hostname, Test::Equal(Value::Text(value))) => {
                Some(SecondaryKey::Hostname(value.clone()))
            }
            (Attribute::Metadata(key), Test::Equal(Value::Text(value))) => {
                Some(SecondaryKey::Metadata(key.clone(), value.clone()))
            }
            _ => None,
        }
    }
}

impl Visibility {
    fn allows(&self, attribute: &Attribute) -> bool {
        match (self, attribute) {
            (Self::Full, _) | (_, Attribute::Peer | Attribute::Incarnation) => true,
            (Self::Projected { hostname, .. }, Attribute::Hostname) => *hostname,
            (Self::Projected { metadata, .. }, Attribute::Metadata(key)) => metadata.contains(key),
        }
    }

    fn validate(&self, attribute: &Attribute) -> Result<(), Error> {
        if let Attribute::Metadata(key) = attribute {
            if !valid_metadata_key(key) {
                return Err(Error::InvalidPredicate);
            }
        }
        if !self.allows(attribute) {
            return Err(Error::HiddenAttribute);
        }
        Ok(())
    }
}

impl View {
    pub(crate) fn new(state: Arc<State>, lease: Lease) -> Self {
        Self {
            state,
            selected: None,
            visibility: Visibility::Full,
            lease,
        }
    }

    pub fn revision(&self) -> u64 {
        self.state.revision
    }

    pub fn lookup(&self, peer: &[u8]) -> Option<Row<'_>> {
        let entry = match &self.selected {
            Some(entries) => entries.iter().find(|entry| entry.member.peer == peer),
            None => self.state.get(peer),
        };
        entry.map(|entry| self.row(entry))
    }

    pub fn first(&self) -> Option<Row<'_>> {
        self.iter().next()
    }

    /// Iterate over the selected rows. Each View contains at most MAX_ROWS rows.
    /// Use Limit to select a smaller result.
    pub fn iter(&self) -> impl Iterator<Item = Row<'_>> {
        self.entries().map(|entry| self.row(entry))
    }

    pub fn derive(&self, operations: &[Operation]) -> Result<Self, Error> {
        self.validate(operations)?;
        let lease = self.lease.derive()?;
        // Consume only an initial limit or an initial filter followed by a
        // limit. Each consumes a prefix of the current candidate order.
        let (limit, remaining) = match operations {
            [Operation::Limit(limit), rest @ ..]
            | [Operation::Filter(_), Operation::Limit(limit), rest @ ..] => (Some(*limit), rest),
            _ => (None, operations),
        };
        let mut entries = if limit == Some(0) {
            Vec::new()
        } else {
            self.candidates(operations.first(), limit)
        };

        for operation in remaining {
            match operation {
                Operation::Filter(predicates) => {
                    entries.retain(|entry| predicates.iter().all(|p| p.matches(&entry.member)));
                }
                Operation::OrderBy(attribute, direction) => entries.sort_by(|left, right| {
                    match (attribute.read(&left.member), attribute.read(&right.member)) {
                        (Some(a), Some(b)) if *direction == Direction::Descending => b.cmp(&a),
                        (Some(a), Some(b)) => a.cmp(&b),
                        (a, b) => b.is_some().cmp(&a.is_some()),
                    }
                }),
                Operation::Limit(limit) => entries.truncate(*limit),
                Operation::Reverse => entries.reverse(),
            }
        }
        Ok(Self {
            state: Arc::clone(&self.state),
            selected: Some(entries),
            visibility: self.visibility.clone(),
            lease,
        })
    }

    /// Keep the selected rows and restore peer order so that a hidden sort key
    /// does not determine the returned order.
    pub fn project(&self, projection: Projection<'_>) -> Result<Self, Error> {
        if projection.metadata_keys.len() > MAX_METADATA
            || projection
                .metadata_keys
                .iter()
                .any(|key| !valid_metadata_key(key))
        {
            return Err(Error::QueryLimit);
        }
        let lease = self.lease.derive()?;
        let metadata = projection
            .metadata_keys
            .iter()
            .copied()
            .filter(|key| match &self.visibility {
                Visibility::Full => true,
                Visibility::Projected { metadata, .. } => metadata.contains(*key),
            })
            .map(str::to_owned)
            .collect();
        let mut selected = self.selected.clone();
        if let Some(entries) = &mut selected {
            entries.sort_unstable_by(|a, b| a.member.peer.cmp(&b.member.peer));
        }

        Ok(Self {
            state: Arc::clone(&self.state),
            selected,
            visibility: Visibility::Projected {
                hostname: projection.hostname && self.visibility.allows(&Attribute::Hostname),
                metadata,
            },
            lease,
        })
    }

    fn row<'a>(&'a self, entry: &'a Entry) -> Row<'a> {
        Row {
            member: &entry.member,
            visibility: &self.visibility,
        }
    }

    fn entries(&self) -> impl Iterator<Item = &Arc<Entry>> {
        let base = self.selected.is_none().then(|| self.state.entries());
        self.selected
            .iter()
            .flatten()
            .chain(base.into_iter().flatten())
    }

    fn candidates(&self, first: Option<&Operation>, limit: Option<usize>) -> Vec<Arc<Entry>> {
        let predicates = match first {
            Some(Operation::Filter(predicates)) => predicates.as_slice(),
            _ => &[],
        };

        // Index buckets have the base relation's peer order. A derived View
        // must use its selected rows and their current order.
        if self.selected.is_none() {
            for predicate in predicates {
                if let (Attribute::Peer, Test::Equal(Value::Peer(peer))) =
                    (&predicate.attribute, &predicate.test)
                {
                    return collect_candidates(self.state.get(peer).into_iter(), predicates, limit);
                }
                if let Some(key) = predicate.secondary_key() {
                    return collect_candidates(self.state.matching(&key), predicates, limit);
                }
            }
        }
        collect_candidates(self.entries(), predicates, limit)
    }

    fn validate(&self, operations: &[Operation]) -> Result<(), Error> {
        if operations.len() > MAX_STAGES {
            return Err(Error::QueryLimit);
        }
        for operation in operations {
            match operation {
                Operation::Filter(predicates) if predicates.len() <= MAX_PREDICATES => {
                    for predicate in predicates {
                        predicate.validate(&self.visibility)?;
                    }
                }
                Operation::OrderBy(attribute, _) => self.visibility.validate(attribute)?,
                Operation::Limit(limit) if *limit <= MAX_ROWS => {}
                Operation::Reverse => {}
                _ => return Err(Error::QueryLimit),
            }
        }
        Ok(())
    }
}

fn collect_candidates<'a>(
    entries: impl Iterator<Item = &'a Arc<Entry>>,
    predicates: &[Predicate],
    limit: Option<usize>,
) -> Vec<Arc<Entry>> {
    match limit {
        Some(limit) if predicates.is_empty() => entries.take(limit).cloned().collect(),
        Some(limit) => entries
            .filter(|entry| predicates.iter().all(|p| p.matches(&entry.member)))
            .take(limit)
            .cloned()
            .collect(),
        None => entries.cloned().collect(),
    }
}

impl<'a> Row<'a> {
    pub fn peer(&self) -> &'a [u8] {
        &self.member.peer
    }

    pub fn incarnation(&self) -> u128 {
        self.member.incarnation
    }

    pub fn hostname(&self) -> Option<&'a str> {
        if self.visibility.allows(&Attribute::Hostname) {
            return self.member.hostname.as_deref();
        }
        None
    }

    pub fn metadata(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        let visibility = self.visibility;
        self.member
            .metadata
            .iter()
            .filter(move |(key, _)| match visibility {
                Visibility::Full => true,
                Visibility::Projected { metadata, .. } => metadata.contains(*key),
            })
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }
}
