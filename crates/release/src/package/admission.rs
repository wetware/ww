//! Work accounting for one caller-selected release admission.
use super::*;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug)]
pub struct AdmissionLimits {
    pub visits: u64,
    pub read_bytes: u64,
    pub logical_bytes: u64,
    pub reads: u64,
    pub decodes: u64,
    pub processing_bytes: u64,
    pub entries: u64,
    pub cache_bytes: usize,
}

impl AdmissionLimits {
    pub(super) fn digest_cache_bytes(&self) -> usize {
        self.cache_bytes / 8
    }
}

impl Default for AdmissionLimits {
    fn default() -> Self {
        Self {
            visits: 262_144,
            read_bytes: 4 << 30,
            logical_bytes: 4 << 30,
            reads: 262_144,
            decodes: 262_144,
            processing_bytes: 8 << 30,
            entries: 4_194_304,
            cache_bytes: 8 << 20,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct AdmissionUsage {
    pub visits: u64,
    pub read_bytes: u64,
    pub logical_bytes: u64,
    pub reads: u64,
    pub decodes: u64,
    pub processing_bytes: u64,
    pub entries: u64,
}

#[derive(Debug)]
pub struct AdmissionExceeded(pub &'static str);
impl std::fmt::Display for AdmissionExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "release admission {} limit exceeded", self.0)
    }
}
impl std::error::Error for AdmissionExceeded {}

#[derive(Clone, Debug)]
pub struct Admission(Option<Arc<(AdmissionLimits, Mutex<AdmissionUsage>)>>);
impl Admission {
    pub fn new(limits: AdmissionLimits) -> Self {
        Self(Some(Arc::new((
            limits,
            Mutex::new(AdmissionUsage::default()),
        ))))
    }
    pub(super) fn unmetered() -> Self {
        Self(None)
    }
    pub fn usage(&self) -> AdmissionUsage {
        self.0
            .as_ref()
            .map_or_else(AdmissionUsage::default, |state| *state.1.lock().unwrap())
    }
    pub fn projection(&self) -> Self {
        Self(
            self.0
                .as_ref()
                .map(|state| Arc::new((state.0, Mutex::new(self.usage())))),
        )
    }
    pub fn charge_usage(&self, usage: &AdmissionUsage) -> Result<()> {
        self.visit(usage.visits)?;
        self.read(usage.read_bytes)?;
        self.logical(usage.logical_bytes)?;
        self.charge(usage.reads, "read starts", |u| &mut u.reads, |l| l.reads)?;
        self.charge(usage.decodes, "decodes", |u| &mut u.decodes, |l| l.decodes)?;
        self.hash(usage.processing_bytes)?;
        self.entries(usage.entries)
    }
    pub fn limits(&self) -> Option<AdmissionLimits> {
        self.0.as_ref().map(|state| state.0)
    }
    fn charge(
        &self,
        count: u64,
        name: &'static str,
        counter: impl FnOnce(&mut AdmissionUsage) -> &mut u64,
        limit: impl FnOnce(&AdmissionLimits) -> u64,
    ) -> Result<()> {
        if let Some(state) = &self.0 {
            let mut usage = state.1.lock().unwrap();
            let value = counter(&mut usage);
            *value = value
                .checked_add(count)
                .filter(|n| *n <= limit(&state.0))
                .ok_or(AdmissionExceeded(name))?;
        }
        Ok(())
    }
    pub fn visit(&self, count: u64) -> Result<()> {
        self.charge(count, "logical visits", |u| &mut u.visits, |l| l.visits)
    }
    pub fn logical(&self, bytes: u64) -> Result<()> {
        self.charge(
            bytes,
            "logical bytes",
            |u| &mut u.logical_bytes,
            |l| l.logical_bytes,
        )
    }
    pub fn read(&self, bytes: u64) -> Result<()> {
        self.charge(bytes, "read bytes", |u| &mut u.read_bytes, |l| l.read_bytes)
    }
    pub fn start_read(&self) -> Result<()> {
        self.charge(1, "read starts", |u| &mut u.reads, |l| l.reads)
    }
    pub fn decode(&self, bytes: u64) -> Result<()> {
        self.charge(1, "decodes", |u| &mut u.decodes, |l| l.decodes)?;
        self.hash(bytes)
    }
    pub fn entries(&self, count: u64) -> Result<()> {
        self.charge(count, "entries", |u| &mut u.entries, |l| l.entries)
    }
    pub fn hash(&self, bytes: u64) -> Result<()> {
        self.charge(
            bytes,
            "processed bytes",
            |u| &mut u.processing_bytes,
            |l| l.processing_bytes,
        )
    }
}

pub(super) enum Structure {
    Raw,
    Pb(PbNode),
    Map(Vec<Cid>),
}
pub(super) struct BlockInfo {
    pub length: usize,
    pub structure: Structure,
}
impl BlockInfo {
    pub fn links(&self) -> Vec<Cid> {
        match &self.structure {
            Structure::Raw => Vec::new(),
            Structure::Pb(node) => node.links.iter().map(|l| l.cid).collect(),
            Structure::Map(links) => links.clone(),
        }
    }
    pub fn pb(&self) -> Result<&PbNode> {
        match &self.structure {
            Structure::Pb(node) => Ok(node),
            _ => bail!("expected DAG-PB block"),
        }
    }
    fn cache_charge(&self) -> usize {
        // Include allocator/BTreeMap/Arc overhead, vector capacity, owned PB
        // names and the backing allocation for Bytes slices of encoded input.
        let base = 1024 + self.length;
        match &self.structure {
            Structure::Raw => 1024,
            Structure::Pb(node) => {
                base + node.links.capacity() * std::mem::size_of::<PbLink>()
                    + node
                        .links
                        .iter()
                        .map(|l| l.name.as_ref().map_or(0, |s| s.capacity() + 32))
                        .sum::<usize>()
            }
            Structure::Map(links) => base + links.capacity() * std::mem::size_of::<Cid>(),
        }
    }
}

#[derive(Default)]
pub(super) struct BlockCache {
    charge: usize,
    entries: BTreeMap<Cid, Arc<BlockInfo>>,
}
impl BlockCache {
    pub fn get(&self, cid: &Cid) -> Option<Arc<BlockInfo>> {
        self.entries.get(cid).cloned()
    }
    pub fn insert(&mut self, cid: Cid, info: Arc<BlockInfo>, limit: usize) {
        let cost = info.cache_charge();
        if cost > limit || self.entries.contains_key(&cid) {
            return;
        }
        // Keep the first entries. An uncached lookup is always reverified.
        if self.charge > limit - cost {
            return;
        }
        self.charge += cost;
        self.entries.insert(cid, info);
    }
}
