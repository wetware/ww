//! Persistent module definitions keyed by checked module generation and
//! source-order definition position. A generation becomes visible only after
//! the frontend evaluation starts; each initializer runs at most once.

use super::evaluate::Stored;
use super::heap;
use super::plan::Resolved;
use super::types::{Catalog, TypeRegistry};
use super::{charge, Failure, Handle};
use glia_frontend::analysis::session::Checked;
use glia_frontend::phrase::descriptors::Translation;
use glia_frontend::phrase::{Call, Kind, Operation, Pattern, Producer, TypeId, TypeTable};
use glia_frontend::source::{ModuleGeneration, ModuleIdentity};
use glia_frontend::types::{BindingId, Error, Graph, Origin, Shape, Ty};
use glia_frontend::Comparison;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct ModuleKey {
    generation: ModuleGeneration,
    ordinal: usize,
}

#[derive(Debug)]
struct ProducerInfo {
    key: ModuleKey,
    shape: Shape,
    identity: ModuleIdentity,
    function_display: Option<String>,
}

pub(super) struct ModuleBody {
    pub types: TypeTable,
    pub results: Vec<Option<TypeId>>,
    pub patterns: Vec<Pattern>,
    pub descriptors: Translation,
    pub operations: Vec<Operation>,
    pub calls: Vec<Call>,
    pub refs: Vec<Resolved>,
}

impl ModuleBody {
    pub(super) fn retained(&self) -> usize {
        self.types
            .retained_bytes()
            .saturating_add(
                self.results
                    .capacity()
                    .saturating_mul(size_of::<Option<TypeId>>()),
            )
            .saturating_add(
                self.patterns
                    .capacity()
                    .saturating_mul(size_of::<Pattern>()),
            )
            .saturating_add(self.descriptors.retained_bytes())
            .saturating_add(
                self.operations
                    .capacity()
                    .saturating_mul(size_of::<Operation>()),
            )
            .saturating_add(self.calls.capacity().saturating_mul(size_of::<Call>()))
            .saturating_add(self.refs.capacity().saturating_mul(size_of::<Resolved>()))
    }
}

pub(super) struct ModuleEntry {
    pub key: ModuleKey,
    pub identity: ModuleIdentity,
    pub parameter: Option<BindingId>,
    pub discard: bool,
    pub needs_root: bool,
    pub initialized: bool,
    pub value: Option<Stored>,
    pub body: Option<ModuleBody>,
    pub function_display: Option<String>,
}

impl ModuleEntry {
    pub(super) fn body_bytes(&self) -> usize {
        self.body
            .as_ref()
            .map_or(0, ModuleBody::retained)
            .saturating_add(
                self.function_display
                    .as_ref()
                    .map_or(0, |display| display.capacity()),
            )
    }
}

#[derive(Default)]
pub(super) struct ModuleCache {
    pub entries: Vec<ModuleEntry>,
}

impl ModuleCache {
    pub(super) fn find(&self, key: ModuleKey) -> Option<usize> {
        self.entries.iter().position(|entry| entry.key == key)
    }

    pub(super) fn entry(&self, index: usize) -> Option<&ModuleEntry> {
        self.entries.get(index)
    }

    pub(super) fn entry_mut(&mut self, index: usize) -> Option<&mut ModuleEntry> {
        self.entries.get_mut(index)
    }

    pub(super) fn reserve(&mut self, additional: usize) -> Result<(), Error> {
        self.entries
            .try_reserve(additional)
            .map_err(|_| Error::Allocation)
    }

    pub(super) fn commit(&mut self, entries: Vec<ModuleEntry>) {
        debug_assert!(self.entries.capacity() - self.entries.len() >= entries.len());
        self.entries.extend(entries);
    }
}

pub(super) struct ModuleAdmission {
    pub pending: Vec<ModuleEntry>,
    pub initializers: Vec<usize>,
    pub roots: Vec<Option<heap::Root>>,
    pub records: usize,
    pub retained: usize,
}

fn supported_shape(
    graph: &Graph,
    ty: Ty,
    work: &mut u32,
    origin: &Origin,
) -> Result<Shape, Failure> {
    let (_, shape) = graph.resolve(ty, work)?;
    match shape {
        Shape::Unit
        | Shape::I32
        | Shape::Bool
        | Shape::Pair(..)
        | Shape::Tuple(_)
        | Shape::Nominal { .. } => Ok(shape),
        Shape::Arrow {
            argument, result, ..
        } => {
            supported_shape(graph, argument, work, origin)?;
            supported_shape(graph, result, work, origin)?;
            Ok(shape)
        }
        _ => Err(Failure::Unsupported(origin.clone())),
    }
}

fn producer_info<V>(
    view: &Checked<'_, V>,
    producer: &Producer,
    names: &TypeRegistry,
    catalog: &Catalog,
    work: &mut u32,
) -> Result<ProducerInfo, Failure> {
    let mut analysis = None;
    for (index, dependency) in view.dependencies().iter().enumerate() {
        charge(work, 1)?;
        if dependency.origin_source() == producer.declaration.origin.source
            && dependency.module_identity().is_some()
            && analysis.replace(index).is_some()
        {
            return Err(Error::InvalidHandle.into());
        }
    }
    let analysis_index = analysis.ok_or(Error::InvalidHandle)?;
    let dependency = &view.dependencies()[analysis_index];
    if dependency
        .module_identity()
        .ok_or(Error::InvalidHandle)?
        .generation()
        != producer.generation
    {
        return Err(Error::InvalidHandle.into());
    }
    let (judgment, _, _) = dependency
        .graph()
        .initializer(producer.declaration.binding)?;
    let shape = supported_shape(
        dependency.graph(),
        judgment.ty,
        work,
        &producer.declaration.origin,
    )?;
    let function_display =
        super::types::describe_function(dependency.graph(), judgment.ty, names, catalog, work)?;
    Ok(ProducerInfo {
        key: ModuleKey {
            generation: producer.generation,
            ordinal: producer.ordinal,
        },
        shape,
        identity: dependency
            .module_identity()
            .ok_or(Error::InvalidHandle)?
            .clone(),
        function_display,
    })
}

fn copy_pattern(pattern: &Pattern) -> Pattern {
    Pattern {
        projection: pattern.projection,
        test: pattern.test,
        ty: pattern.ty,
        origin: pattern.origin.clone(),
    }
}

fn copy_block(
    producer: &Producer,
    handles: &[Handle],
    registry: &mut TypeRegistry,
    catalog: &Catalog,
    translation: Translation,
    work: &mut u32,
) -> Result<ModuleBody, Failure> {
    let block = &producer.body;
    let operations = &block.operations;
    let calls = &block.calls;
    charge(
        work,
        operations
            .len()
            .saturating_add(calls.len())
            .saturating_add(block.results.len())
            .saturating_add(block.patterns.len())
            .saturating_add(1),
    )?;
    registry.register_block(
        &block.types,
        &translation,
        &block.results,
        &block.patterns,
        operations,
        catalog,
        work,
    )?;
    let copied_types = block.types.clone();
    let mut copied_results = Vec::new();
    copied_results
        .try_reserve_exact(block.results.len())
        .map_err(|_| Error::Allocation)?;
    copied_results.extend_from_slice(&block.results);
    let mut copied_patterns = Vec::new();
    copied_patterns
        .try_reserve_exact(block.patterns.len())
        .map_err(|_| Error::Allocation)?;
    for pattern in &block.patterns {
        copied_patterns.push(copy_pattern(pattern));
    }
    let mut copied_operations = Vec::new();
    copied_operations
        .try_reserve_exact(operations.len())
        .map_err(|_| Error::Allocation)?;
    let mut copied_calls = Vec::new();
    copied_calls
        .try_reserve_exact(calls.len())
        .map_err(|_| Error::Allocation)?;
    let mut refs = Vec::new();
    refs.try_reserve_exact(operations.len())
        .map_err(|_| Error::Allocation)?;
    let parameter = producer.declaration.parameter;
    let result_descriptor = |pc: usize| {
        block
            .results
            .get(pc)
            .copied()
            .flatten()
            .and_then(|id| translation.descriptor(id))
    };
    for (pc, operation) in operations.iter().enumerate() {
        let resolved = match &operation.kind {
            Kind::ImportLoad { producer, .. } | Kind::ImportCall { producer, .. } => {
                let handle = *handles.get(*producer).ok_or(Error::InvalidHandle)?;
                if !matches!(handle, Handle::Module { .. }) {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::Prior(handle)
            }
            Kind::Load(reference) => {
                if Some(reference.binding) == parameter {
                    Resolved::Formal
                } else {
                    return Err(Error::InvalidHandle.into());
                }
            }
            Kind::Local(_) => Resolved::None,
            Kind::Try {
                start,
                end,
                otherwise,
            } => {
                if *start > *end || *end > block.patterns.len() {
                    return Err(Error::InvalidHandle.into());
                }
                if otherwise.is_some_and(|target| target > operations.len()) {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::None
            }
            Kind::Tuple(_) | Kind::Construct { .. } => {
                if result_descriptor(pc).is_none() {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::None
            }
            Kind::Equal {
                operand,
                comparison,
            } => {
                if !matches!(*comparison, Comparison::Equal | Comparison::NotEqual) {
                    return Err(Failure::Unsupported(operation.origin.clone()));
                }
                if translation.descriptor(*operand).is_none() {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::None
            }
            Kind::Unit
            | Kind::I32(_)
            | Kind::Bool(_)
            | Kind::Apply
            | Kind::Arithmetic(_)
            | Kind::Compare(_)
            | Kind::BranchFalse(_)
            | Kind::Jump(_) => Resolved::None,
            _ => return Err(Error::InvalidHandle.into()),
        };
        refs.push(resolved);
        copied_operations.push(Operation {
            kind: operation.kind,
            origin: operation.origin.clone(),
            result: operation.result,
            arithmetic: operation.arithmetic.clone(),
        });
    }
    for call in calls {
        copied_calls.push(Call {
            operation: call.operation,
            tail: call.tail,
            reference_origin: call.reference_origin.clone(),
            callee: call.callee,
            argument: call.argument,
            evaluated: call.evaluated,
            latent: call.latent,
            effect: call.effect,
        });
    }
    Ok(ModuleBody {
        types: copied_types,
        results: copied_results,
        patterns: copied_patterns,
        descriptors: translation,
        operations: copied_operations,
        calls: copied_calls,
        refs,
    })
}

pub(super) fn admit(
    view: &Checked<'_, Handle>,
    modules: &mut ModuleCache,
    registry: &mut TypeRegistry,
    catalog: &Catalog,
    translations: Vec<Translation>,
    plan: &glia_frontend::phrase::Plan,
    work: &mut u32,
) -> Result<(Vec<Handle>, ModuleAdmission), Failure> {
    let mut translations = translations.into_iter().map(Some).collect::<Vec<_>>();
    let producers = plan.producers();
    if producers.is_empty() {
        return Ok((
            Vec::new(),
            ModuleAdmission {
                pending: Vec::new(),
                initializers: Vec::new(),
                roots: Vec::new(),
                records: 0,
                retained: 0,
            },
        ));
    }
    let mut infos = Vec::new();
    infos
        .try_reserve_exact(producers.len())
        .map_err(|_| Error::Allocation)?;
    for producer in producers {
        charge(work, 1)?;
        infos.push(producer_info(view, producer, registry, catalog, work)?);
    }

    let base = modules.entries.len();
    let mut new_entries = Vec::new();
    new_entries
        .try_reserve_exact(producers.len())
        .map_err(|_| Error::Allocation)?;
    for (producer_index, info) in infos.iter().enumerate() {
        if new_entries
            .iter()
            .any(|(key, ..): &(ModuleKey, usize, Shape)| *key == info.key)
        {
            continue;
        }
        charge(work, 1 + modules.entries.len() + new_entries.len())?;
        if modules.find(info.key).is_some() {
            continue;
        }
        new_entries.push((info.key, producer_index, info.shape));
    }
    modules
        .reserve(new_entries.len())
        .map_err(|_| Error::Allocation)?;
    let mut pending = Vec::new();
    pending
        .try_reserve_exact(new_entries.len())
        .map_err(|_| Error::Allocation)?;

    let mut handles = Vec::new();
    handles
        .try_reserve_exact(producers.len())
        .map_err(|_| Error::Allocation)?;
    for info in &infos {
        charge(work, 1 + new_entries.len() + modules.entries.len())?;
        let handle = if let Some(position) = new_entries
            .iter()
            .position(|(key, ..): &(ModuleKey, usize, Shape)| *key == info.key)
        {
            Handle::Module {
                index: base + position,
            }
        } else {
            let index = modules.find(info.key).ok_or(Error::InvalidHandle)?;
            Handle::Module { index }
        };
        handles.push(handle);
    }

    for (key, producer_index, shape) in &new_entries {
        let producer = &producers[*producer_index];
        let parameter = producer.declaration.parameter;
        let initialized = parameter.is_some();
        let needs_root = parameter.is_none() && !producer.discard && *shape == Shape::I32;
        let translation = translations
            .get_mut(*producer_index)
            .and_then(Option::take)
            .ok_or(Error::InvalidHandle)?;
        let body = copy_block(producer, &handles, registry, catalog, translation, work)?;
        let identity = infos[*producer_index].identity.clone();
        let function_display = infos
            .get_mut(*producer_index)
            .and_then(|info| info.function_display.take());
        pending.push(ModuleEntry {
            key: *key,
            identity,
            parameter,
            discard: producer.discard,
            needs_root,
            initialized,
            value: None,
            body: Some(body),
            function_display,
        });
    }

    let mut initializers = Vec::new();
    initializers
        .try_reserve_exact(plan.initializers().len())
        .map_err(|_| Error::Allocation)?;
    for &producer_index in plan.initializers() {
        charge(work, 1 + initializers.len())?;
        let handle = *handles.get(producer_index).ok_or(Error::InvalidHandle)?;
        let Handle::Module { index } = handle else {
            return Err(Error::InvalidHandle.into());
        };
        let (parameter, initialized) = if index < base {
            let entry = modules.entry(index).ok_or(Error::InvalidHandle)?;
            (entry.parameter, entry.initialized)
        } else {
            let entry = pending.get(index - base).ok_or(Error::InvalidHandle)?;
            (entry.parameter, entry.initialized)
        };
        if parameter.is_none() && !initialized && !initializers.contains(&index) {
            initializers.push(index);
        }
    }

    let mut roots: Vec<Option<heap::Root>> = Vec::new();
    roots
        .try_reserve_exact(initializers.len())
        .map_err(|_| Error::Allocation)?;
    for &index in &initializers {
        charge(work, 1)?;
        let needs_root = if index < base {
            modules.entry(index).ok_or(Error::InvalidHandle)?.needs_root
        } else {
            pending
                .get(index - base)
                .ok_or(Error::InvalidHandle)?
                .needs_root
        };
        roots.push(if needs_root {
            Some(heap::Root::reserve().ok_or(Failure::Limit)?)
        } else {
            None
        });
    }

    let mut retained = 0usize;
    let mut records = 0usize;
    for entry in &pending {
        charge(work, 1)?;
        retained = retained
            .saturating_add(size_of::<ModuleEntry>())
            .saturating_add(entry.body_bytes());
        records =
            records.saturating_add(entry.body.as_ref().map_or(0, |body| body.operations.len()));
    }
    Ok((
        handles,
        ModuleAdmission {
            pending,
            initializers,
            roots,
            records,
            retained,
        },
    ))
}
