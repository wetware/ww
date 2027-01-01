//! Internal execution rights. Only explicitly configured backends are eligible.
//! Only the Host supplies traversal roots and prepared native profiles.
use super::issuance::Scope;
#[cfg(native_cells)]
use crate::native::{Allocation, Limits, Restrictions};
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
    #[cfg(native_pull)]
    pub acquire_native: bool,
    #[cfg(native_cells)]
    pub native: Selection<'a, (Cid, &'a str)>,
}

#[derive(Default)]
pub(super) struct RestrictionsByBackend {
    pub wasm: Option<FuelLimits>,
    #[cfg(native_cells)]
    pub native: Option<Restrictions>,
}

#[derive(Clone)]
pub(super) struct Rights {
    pub wasm: WasmAccess,
    pub fuel: FuelLimits,
    #[cfg(native_pull)]
    pub container_pull: Option<crate::container_pull::Settings>,
    #[cfg(native_cells)]
    pub native: Option<(Allocation, Limits)>,
}

impl Rights {
    #[cfg(native_cells)]
    fn can_pull_containers(&self) -> bool {
        #[cfg(native_pull)]
        return self.container_pull.is_some();
        #[cfg(not(native_pull))]
        false
    }

    pub fn template(&self) -> Option<Request<'static>> {
        let wasm = !matches!(self.wasm.images, Scope::Disabled);
        #[cfg(native_cells)]
        let available = wasm || self.native.is_some();
        #[cfg(not(native_cells))]
        let available = wasm;
        #[cfg(native_pull)]
        let available = available || self.container_pull.is_some();
        available.then_some(Request {
            wasm: if wasm {
                Selection::Any
            } else {
                Selection::None
            },
            acquire_wasm: wasm && self.wasm.acquire,
            #[cfg(native_pull)]
            acquire_native: self.container_pull.is_some(),
            #[cfg(native_cells)]
            native: if self.native.is_some() || self.can_pull_containers() {
                Selection::Any
            } else {
                Selection::None
            },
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
            #[cfg(native_pull)]
            if request.acquire_native {
                if self.container_pull.is_none() {
                    return Err(denied());
                }
                // A finite prepared identity cannot authorize traversal of
                // an unresolved registry reference or UnixFS layout.
                #[cfg(native_cells)]
                if !matches!(request.native, Selection::Any) {
                    return Err(denied());
                }
            } else {
                next.container_pull = None;
            }
            #[cfg(native_cells)]
            {
                next.native = match request.native {
                    Selection::None => None,
                    Selection::Any if self.native.is_some() || next.can_pull_containers() => {
                        self.native.clone()
                    }
                    // One provisioned profile per grant in the trial. A second
                    // selector is either a duplicate or outside that grant.
                    Selection::Only([(manifest, platform)]) => {
                        Some(self.prepared(*manifest, platform)?)
                    }
                    _ => return Err(denied()),
                };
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
        #[cfg(native_cells)]
        if let Some(restrictions) = limits.native {
            let (_, ceiling) = next.native.as_mut().ok_or_else(denied)?;
            *ceiling = ceiling.restrict(restrictions)?;
        }
        Ok(next)
    }

    // The profile is host-owned. A manifest and platform can select this
    // grant's profile but cannot replace its mode, archive or adapter pins.
    #[cfg(native_cells)]
    pub fn prepared(&self, manifest: Cid, platform: &str) -> capnp::Result<(Allocation, Limits)> {
        let (profile, limits) = self.native.as_ref().ok_or_else(denied)?;
        check_profile(profile, manifest, platform)?;
        Ok((profile.clone(), *limits))
    }
}

#[cfg(native_cells)]
pub(super) fn check_profile(
    profile: &Allocation,
    manifest: Cid,
    platform: &str,
) -> capnp::Result<()> {
    if platform != "linux/arm64" || manifest != profile.identity()? {
        return Err(denied());
    }
    Ok(())
}

#[cfg(native_cells)]
pub(super) fn read_container(
    image: crate::system_capnp::container_image::Reader<'_>,
) -> capnp::Result<(Cid, &'static str)> {
    let image = native_oci::ContainerImage::from_wire(
        image.get_manifest()?,
        image.get_platform()?.to_str()?,
    )
    .map_err(|_| denied())?;
    Ok((image.manifest(), image.platform()))
}

/// Keep explicit requests as a sequence until subset and duplicate checks.
enum BackendRequest<T> {
    None,
    Any,
    Only(Vec<T>),
}

pub(super) struct WireScope {
    wasm: BackendRequest<Cid>,
    #[cfg(native_cells)]
    native: BackendRequest<(Cid, &'static str)>,
    pub acquire: bool,
    #[cfg(native_pull)]
    pub acquire_native: bool,
}

impl WireScope {
    pub fn request(&self) -> Request<'_> {
        Request {
            wasm: match &self.wasm {
                BackendRequest::None => Selection::None,
                BackendRequest::Any => Selection::Any,
                BackendRequest::Only(ids) => Selection::Only(ids),
            },
            acquire_wasm: self.acquire,
            #[cfg(native_pull)]
            acquire_native: self.acquire_native,
            #[cfg(native_cells)]
            native: match &self.native {
                BackendRequest::None => Selection::None,
                BackendRequest::Any => Selection::Any,
                BackendRequest::Only(ids) => Selection::Only(ids),
            },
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
    #[cfg(not(native_pull))]
    if wire.get_acquire_containers() {
        return Err(denied());
    }
    #[cfg(native_pull)]
    let acquire_native = wire.get_acquire_containers();
    #[cfg(not(native_cells))]
    match wire.get_containers()?.which()? {
        container_selection::None(()) if !wire.get_acquire_containers() => {}
        #[cfg(native_pull)]
        container_selection::Any(()) if acquire_native => {}
        _ => return Err(capnp::Error::failed("container execution withheld".into())),
    }
    #[cfg(native_cells)]
    let native = match wire.get_containers()?.which()? {
        container_selection::None(()) if wire.get_acquire_containers() => return Err(denied()),
        container_selection::None(()) => BackendRequest::None,
        container_selection::Any(()) => BackendRequest::Any,
        container_selection::Only(images) => {
            let images = images?;
            // A grant has exactly one prepared profile. A longer list
            // necessarily duplicates a selection or exceeds the ceiling.
            if images.len() != 1 {
                return Err(denied());
            }
            BackendRequest::Only(vec![read_container(images.get(0))?])
        }
    };
    let acquire = wire.get_acquire_wasm();
    let wasm = match wire.get_wasm()?.which()? {
        wasm_selection::None(()) if acquire => return Err(denied()),
        wasm_selection::None(()) => BackendRequest::None,
        wasm_selection::Any(()) => BackendRequest::Any,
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
            BackendRequest::Only(selected)
        }
    };
    Ok(WireScope {
        wasm,
        acquire,
        #[cfg(native_pull)]
        acquire_native,
        #[cfg(native_cells)]
        native,
    })
}

pub(super) fn restrictions(
    wire: crate::system_capnp::resource_limits::Reader<'_>,
) -> capnp::Result<RestrictionsByBackend> {
    #[cfg(not(native_cells))]
    let limits = super::read_limits(wire)?;
    #[cfg(native_cells)]
    let limits = super::read_wasm_limits(wire)?;
    Ok(RestrictionsByBackend {
        wasm: wire.has_wasm().then_some(limits),
        #[cfg(native_cells)]
        native: wire
            .has_native()
            .then(|| Restrictions::read(wire))
            .transpose()?,
    })
}
