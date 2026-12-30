//! Internal execution rights. Container issuance stays withheld in the Wasm cutover.
use super::issuance::Scope;
use cell::proc::FuelLimits;
use cid::Cid;

fn denied() -> capnp::Error {
    capnp::Error::failed("execution outside grant".into())
}

impl Scope {
    pub(super) fn contains(&self, cid: &Cid) -> bool {
        match self {
            Self::Disabled => false,
            Self::General => true,
            Self::Images(set) => set.contains(cid),
        }
    }

    fn narrow(&self, requested: Selection<'_, Cid>) -> capnp::Result<Self> {
        match requested {
            Selection::None => Ok(Self::Disabled),
            Selection::Any if !matches!(self, Self::Disabled) => Ok(self.clone()),
            Selection::Only(ids) if (1..=128).contains(&ids.len()) => {
                let mut selected = std::collections::HashSet::with_capacity(ids.len());
                for id in ids {
                    if !canonical_wasm(id) || !self.contains(id) || !selected.insert(*id) {
                        return Err(denied());
                    }
                }
                Ok(Self::Images(selected))
            }
            _ => Err(denied()),
        }
    }
}

pub(super) fn canonical_wasm(cid: &Cid) -> bool {
    cid.version() == cid::Version::V1
        && cid.codec() == 0x55
        && cid.hash().code() == 0x1e
        && cid.hash().size() == 32
}

#[derive(Clone, Default)]
pub(super) struct WasmAccess {
    pub images: Scope,
    pub acquire: bool,
    // Traversal grants include disclosure of verified misses and directories.
    // Unknown locators cannot be authorized by the final executable digest.
    pub traversal: Scope,
}

impl WasmAccess {
    pub fn new(images: Scope, acquire: bool) -> Self {
        let acquire = acquire && !matches!(images, Scope::Disabled);
        let traversal = if acquire && matches!(images, Scope::General) {
            Scope::General
        } else {
            Scope::Disabled
        };
        Self {
            images,
            acquire,
            traversal,
        }
    }
    pub fn general(provisioned: bool) -> Self {
        Self::new(Scope::General, provisioned)
    }

    pub fn execute(&self, cid: &Cid) -> capnp::Result<()> {
        if canonical_wasm(cid) && self.images.contains(cid) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    pub fn source(&self, root: &Cid) -> capnp::Result<()> {
        if !self.acquire || matches!(self.images, Scope::Disabled) {
            return Err(denied());
        }
        if canonical_wasm(root) {
            self.execute(root)
        } else if self.traversal.contains(root) {
            Ok(())
        } else {
            Err(denied())
        }
    }
}

// Keep the request as a sequence until validation. Converting to a set
// during decoding would erase duplicates and hide excessive input lengths.
#[derive(Clone, Copy, Default)]
pub(super) enum Selection<'a, T> {
    #[default]
    None,
    Any,
    Only(&'a [T]),
}

#[derive(Default)]
pub(super) struct Request<'a> {
    pub wasm: Selection<'a, Cid>,
    pub acquire_wasm: bool,
}

#[derive(Default)]
pub(super) struct RestrictionsByBackend {
    pub wasm: Option<FuelLimits>,
}

#[derive(Clone)]
pub(super) struct Rights {
    pub wasm: WasmAccess,
    pub fuel: FuelLimits,
}

impl Rights {
    pub fn template(&self) -> Option<Request<'static>> {
        let wasm = !matches!(self.wasm.images, Scope::Disabled);
        wasm.then_some(Request {
            wasm: Selection::Any,
            acquire_wasm: self.wasm.acquire,
        })
    }

    pub fn restrict(
        &self,
        scope: Option<&Request<'_>>,
        limits: RestrictionsByBackend,
    ) -> capnp::Result<Self> {
        let mut next = self.clone();
        if let Some(request) = scope {
            next.wasm.images = self.wasm.images.narrow(request.wasm)?;
            if request.acquire_wasm
                && (!self.wasm.acquire || matches!(request.wasm, Selection::None))
            {
                return Err(denied());
            }
            next.wasm.acquire = request.acquire_wasm;
            if !request.acquire_wasm
                || (matches!(next.wasm.images, Scope::Images(_))
                    && matches!(next.wasm.traversal, Scope::General))
            {
                // A finite executable list does not imply unrestricted traversal.
                next.wasm.traversal = Scope::Disabled;
            }
        }
        if next.template().is_none() {
            return Err(denied());
        }
        if let Some(fuel) = limits.wasm {
            if matches!(next.wasm.images, Scope::Disabled) {
                return Err(denied());
            }
            next.fuel = next.fuel.intersect(fuel);
        }
        Ok(next)
    }
}

/// Keep explicit requests as a sequence until subset and duplicate checks.
enum WasmRequest {
    None,
    Any,
    Only(Vec<Cid>),
}

pub(super) struct WireScope {
    wasm: WasmRequest,
    pub acquire: bool,
}

impl WireScope {
    pub fn request(&self) -> Request<'_> {
        Request {
            wasm: match &self.wasm {
                WasmRequest::None => Selection::None,
                WasmRequest::Any => Selection::Any,
                WasmRequest::Only(ids) => Selection::Only(ids),
            },
            acquire_wasm: self.acquire,
        }
    }

    pub fn images(&self) -> capnp::Result<Scope> {
        Scope::General.narrow(self.request().wasm)
    }
}

pub(super) fn read_scope(
    wire: crate::system_capnp::execution_scope::Reader<'_>,
) -> capnp::Result<WireScope> {
    use crate::system_capnp::{container_selection, wasm_selection};
    if wire.get_acquire_containers()
        || !matches!(
            wire.get_containers()?.which()?,
            container_selection::None(())
        )
    {
        return Err(capnp::Error::failed("container execution withheld".into()));
    }
    let acquire = wire.get_acquire_wasm();
    let wasm = match wire.get_wasm()?.which()? {
        wasm_selection::None(()) if acquire => return Err(denied()),
        wasm_selection::None(()) => WasmRequest::None,
        wasm_selection::Any(()) => WasmRequest::Any,
        wasm_selection::Only(ids) => {
            let ids = ids?;
            if !(1..=128).contains(&ids.len()) {
                return Err(denied());
            }
            let mut selected = Vec::with_capacity(ids.len() as usize);
            for raw in ids {
                let invalid = || capnp::Error::failed("invalid executable CID".into());
                let raw = raw?;
                if raw.len() != 36 {
                    return Err(invalid());
                }
                let cid = ipfs::cid_identity::decode_cid(raw).map_err(|_| invalid())?;
                if !canonical_wasm(&cid) {
                    return Err(invalid());
                }
                selected.push(cid);
            }
            WasmRequest::Only(selected)
        }
    };
    Ok(WireScope { wasm, acquire })
}

pub(super) fn restrictions(
    wire: crate::system_capnp::resource_limits::Reader<'_>,
) -> capnp::Result<RestrictionsByBackend> {
    let limits = super::read_limits(wire)?;
    Ok(RestrictionsByBackend {
        wasm: wire.has_wasm().then_some(limits),
    })
}
