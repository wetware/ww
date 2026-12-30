//! Resolve a whole declaration group before making any constructor available.
use super::*;
use crate::analysis::Failure::{self, Resource};
use crate::numeric::IntegerKind;
use crate::{Identifier, Name, TypeExpr, TypeExprKind, TypeSyntax};
use std::collections::HashMap;
use TypeTemplateKind as K;

// Maps are indexes only. All traversal and diagnostics follow source order.
type Index<'a> = HashMap<&'a str, usize>;
type External<'a> = HashMap<DeclarationId, ExternalInfo<'a>>;

#[derive(Clone, Copy)]
struct ExternalInfo<'a> {
    equality: &'a EqualitySummary,
    keys: &'a [u32],
}

fn text(tx: &mut Transaction<'_>, input: &str) -> Result<String, Error> {
    tx.charge(input.len())?;
    let mut out = String::new();
    out.try_reserve_exact(input.len())
        .map_err(|_| Error::Allocation)?;
    out.push_str(input);
    Ok(out)
}

fn define<'a>(
    tx: &mut Transaction<'_>,
    source: u32,
    names: &mut Index<'a>,
    name: &'a Identifier,
) -> Result<(), Failure> {
    tx.charge(1 + name.value.len()).map_err(Resource)?;
    names
        .try_reserve(1)
        .map_err(|_| Resource(Error::Allocation))?;
    if names.insert(&name.value, names.len()).is_some() {
        return Err(Failure::DuplicateBinder(Origin {
            source,
            span: name.span.clone(),
        }));
    }
    Ok(())
}

impl TypeDeclaration {
    /// A qualified lookup must use the existing module environment. An
    /// unqualified miss can refer to an older shell declaration.
    pub(crate) fn resolve<'a>(
        tx: &mut Transaction<'_>,
        source: u32,
        generation: Option<crate::source::ModuleGeneration>,
        syntax: &[TypeSyntax],
        mut lookup: impl FnMut(&mut Transaction<'_>, &Name) -> Result<Option<&'a Self>, Error>,
    ) -> Result<Vec<Self>, Failure> {
        let origin = |span: &Span| Origin {
            source,
            span: span.clone(),
        };
        let identity = |ordinal| {
            generation.map_or_else(
                || DeclarationId::new(source, ordinal),
                |owner| DeclarationId::in_module(owner, ordinal),
            )
        };
        let mut headers = Index::new();
        let mut constructors = Index::new();
        for item in syntax {
            define(tx, source, &mut headers, &item.name)?;
            for constructor in &item.constructors {
                define(tx, source, &mut constructors, &constructor.name)?;
            }
        }

        // Without a map or an external key constraint the least fixed point
        // is empty, including for mutually recursive local declarations.
        let mut has_keys = false;
        let mut external = External::new();
        let mut group = Vec::new();
        for (i, item) in syntax.iter().enumerate() {
            let id = identity(i as u32);
            let mut vars = Index::new();
            let mut parameters = Vec::new();
            for param in &item.parameters {
                define(tx, source, &mut vars, param)?;
                push(
                    &mut parameters,
                    TypeParameter {
                        span: param.span.clone(),
                        name: text(tx, &param.value).map_err(Resource)?,
                    },
                )
                .map_err(Resource)?;
            }
            let mut constructors = Vec::new();
            for (ordinal, ctor) in item.constructors.iter().enumerate() {
                let payload = if let Some(expr) = &ctor.payload {
                    Some(template(tx, source, expr, &vars, |tx, name, arity| {
                        let site = origin(&name.member.span);
                        let key = name.member.value.as_str();
                        tx.charge(1 + key.len()).map_err(Resource)?;
                        let local = name.module.is_none().then(|| headers.get(key)).flatten();
                        let (kind, expected, visibility) = if let Some(&j) = local {
                            let target = &syntax[j];
                            (
                                K::Nominal(identity(j as u32)),
                                target.parameters.len(),
                                target.visibility,
                            )
                        } else if let Some(target) = lookup(tx, name).map_err(Resource)? {
                            // Only local headers may point into the tentative group.
                            if target.id.same_group(id) {
                                return Err(Failure::InvalidHandle);
                            }
                            let qualified = name.module.is_some();
                            if qualified && target.visibility == TypeVisibility::Private {
                                return Err(Failure::Unresolved(site));
                            }
                            has_keys |= !target.key_parameters.is_empty();
                            external
                                .try_reserve(1)
                                .map_err(|_| Resource(Error::Allocation))?;
                            external.insert(
                                target.id,
                                ExternalInfo {
                                    equality: if qualified {
                                        &target.public_equality
                                    } else {
                                        &target.equality
                                    },
                                    keys: &target.key_parameters,
                                },
                            );
                            (K::Nominal(target.id), target.arity(), target.visibility)
                        } else {
                            let (kind, arity) = builtin(key)
                                .filter(|_| name.module.is_none())
                                .ok_or_else(|| Failure::Unresolved(site.clone()))?;
                            has_keys |= kind == K::Map;
                            (kind, arity, TypeVisibility::Public)
                        };
                        if arity != expected
                            || (item.visibility == TypeVisibility::Public
                                && visibility == TypeVisibility::Private)
                        {
                            return Err(Failure::Unsupported(site));
                        }
                        Ok(kind)
                    })?)
                } else {
                    None
                };
                push(
                    &mut constructors,
                    ConstructorDeclaration {
                        id: ConstructorId::new(id, ordinal as u32),
                        name: text(tx, &ctor.name.value).map_err(Resource)?,
                        origin: origin(&ctor.name.span),
                        span: ctor.span.clone(),
                        payload,
                    },
                )
                .map_err(Resource)?;
            }
            push(
                &mut group,
                Self {
                    id,
                    name: text(tx, &item.name.value).map_err(Resource)?,
                    origin: origin(&item.name.span),
                    span: item.span.clone(),
                    parameters,
                    visibility: item.visibility,
                    constructors,
                    equality: EqualitySummary::comparable(),
                    public_equality: EqualitySummary::comparable(),
                    key_parameters: Vec::new(),
                },
            )
            .map_err(Resource)?;
        }
        let users = regular(tx, source, &group)?;
        summarize(tx, &mut group, &users, &external, None).map_err(Resource)?;
        // An opt-in exports the defining summary, including requirements
        // reached through private fields. External types already contributed
        // only the rights their defining modules exported.
        for (item, decl) in syntax.iter().zip(&mut group) {
            if let Some(span) = &item.opaque_equality {
                if !decl.equality.comparable {
                    return Err(Failure::Unsupported(origin(span)));
                }
                tx.charge(decl.equality.parameters.len())
                    .map_err(Resource)?;
                for &parameter in &decl.equality.parameters {
                    push(&mut decl.public_equality.parameters, parameter).map_err(Resource)?;
                }
            }
        }
        summarize(tx, &mut group, &users, &external, Some(syntax)).map_err(Resource)?;
        if has_keys {
            summarize_keys(tx, source, &mut group, &users, &external)?;
        }
        Ok(group)
    }
}

fn builtin(name: &str) -> Option<(K, usize)> {
    Some(match name {
        "unit" => (K::Unit, 0),
        "bool" => (K::Bool, 0),
        "i32" => (K::Integer(IntegerKind::I32), 0),
        "u32" => (K::Integer(IntegerKind::U32), 0),
        "i64" => (K::Integer(IntegerKind::I64), 0),
        "u64" => (K::Integer(IntegerKind::U64), 0),
        "string" => (K::String, 0),
        "bytes" => (K::Bytes, 0),
        "Byte" | "byte" | "u8" => (K::Integer(IntegerKind::U8), 0),
        "list" => (K::List, 1),
        "option" => (K::Option, 1),
        "map" => (K::Map, 2),
        _ => return None,
    })
}

fn template(
    tx: &mut Transaction<'_>,
    source: u32,
    expr: &TypeExpr,
    vars: &Index<'_>,
    mut named: impl FnMut(&mut Transaction<'_>, &Name, usize) -> Result<K, Failure>,
) -> Result<TypeTemplate, Failure> {
    use TypeExprKind as E;
    let mut nodes = Vec::new();
    let mut results = Vec::new();
    for part in &expr.nodes {
        tx.charge(1).map_err(Resource)?;
        let site = || Origin {
            source,
            span: part.span.clone(),
        };
        let (kind, arity) = match &part.value {
            E::Unit => (K::Unit, 0),
            E::Variable(name) => {
                tx.charge(name.value.len()).map_err(Resource)?;
                let position = vars
                    .get(name.value.as_str())
                    .ok_or_else(|| Failure::Unresolved(site()))?;
                (K::Variable(*position as u32), 0)
            }
            E::Named(name, count) => (named(tx, name, *count)?, *count),
            E::Tuple(2) => (K::Pair, 2),
            E::Tuple(count) if *count > 2 => (K::Tuple, *count),
            // A fresh latent row at each projection would erase the stored
            // function's effects. Keep explicit arrow fields unavailable.
            _ => return Err(Failure::Unsupported(site())),
        };
        tx.charge(arity).map_err(Resource)?;
        let start = results
            .len()
            .checked_sub(arity)
            .ok_or(Failure::InvalidHandle)?;
        let mut arguments = Vec::new();
        for index in results.drain(start..) {
            push(&mut arguments, index).map_err(Resource)?;
        }
        push(&mut results, nodes.len()).map_err(Resource)?;
        push(
            &mut nodes,
            Node {
                span: part.span.clone(),
                kind,
                key_parameter: false,
                arguments,
            },
        )
        .map_err(Resource)?;
    }
    if results.len() != 1 {
        return Err(Failure::InvalidHandle);
    }
    Ok(TypeTemplate {
        span: expr.span.clone(),
        nodes,
    })
}

fn filled<T: Default>(n: usize) -> Result<Vec<T>, Error> {
    let mut values = Vec::new();
    values.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
    values.resize_with(n, T::default);
    Ok(values)
}

fn fields(declaration: &TypeDeclaration) -> impl Iterator<Item = &TypeTemplate> {
    declaration
        .constructors
        .iter()
        .filter_map(|c| c.payload.as_ref())
}

/// Include all nominal occurrences, including arguments under user containers
/// and parameters that are never inspected by structural equality.
fn regular(
    tx: &mut Transaction<'_>,
    source: u32,
    group: &[TypeDeclaration],
) -> Result<Vec<Vec<usize>>, Failure> {
    let mut dependencies = filled(group.len()).map_err(Resource)?;
    let mut users = filled(group.len()).map_err(Resource)?;
    let mut changed = Vec::new();
    for (i, item) in group.iter().enumerate() {
        tx.charge(1 + item.constructors.len()).map_err(Resource)?;
        for field in fields(item) {
            for (span, kind, arguments) in field.nodes() {
                tx.charge(1 + arguments.len()).map_err(Resource)?;
                let K::Nominal(id) = kind else { continue };
                if !id.same_group(item.id) {
                    continue;
                }
                let j = id.ordinal as usize;
                push(&mut dependencies[i], j).map_err(Resource)?;
                push(&mut users[j], i).map_err(Resource)?;
                if arguments.len() != item.arity()
                    || arguments
                        .iter()
                        .enumerate()
                        .any(|(p, &index)| field.nodes[index].kind != K::Variable(p as u32))
                {
                    push(&mut changed, (i, j, span)).map_err(Resource)?;
                }
            }
        }
    }
    if !changed.is_empty() {
        let groups = components(tx, &dependencies, &users).map_err(Resource)?;
        for (i, j, span) in changed {
            if groups[i] == groups[j] {
                return Err(Failure::Unsupported(Origin {
                    source,
                    span: span.clone(),
                }));
            }
        }
    }
    Ok(users)
}

// Kosaraju's two passes. Both traversal stacks live on the heap.
fn components(
    tx: &mut Transaction<'_>,
    edges: &[Vec<usize>],
    users: &[Vec<usize>],
) -> Result<Vec<usize>, Error> {
    let mut seen = filled::<bool>(edges.len())?;
    let mut finish = Vec::new();
    let mut stack = Vec::new();
    for root in 0..edges.len() {
        push(&mut stack, (root, false))?;
        while let Some((i, done)) = stack.pop() {
            tx.charge(1)?;
            if done {
                push(&mut finish, i)?;
            } else if !seen[i] {
                seen[i] = true;
                push(&mut stack, (i, true))?;
                for &j in &edges[i] {
                    push(&mut stack, (j, false))?;
                }
            }
        }
    }
    let mut group = filled(edges.len())?;
    let mut pending = Vec::new();
    for root in finish.into_iter().rev() {
        push(&mut pending, root)?;
        while let Some(i) = pending.pop() {
            tx.charge(1)?;
            if seen[i] {
                seen[i] = false;
                group[i] = root;
                for &j in &users[i] {
                    push(&mut pending, j)?;
                }
            }
        }
    }
    Ok(group)
}

// Start with no requirements. Each change either adds a stored parameter
// or excludes equality permanently. Revisit only the users of a changed type.
fn summarize(
    tx: &mut Transaction<'_>,
    group: &mut [TypeDeclaration],
    users: &[Vec<usize>],
    external: &External<'_>,
    exports: Option<&[TypeSyntax]>,
) -> Result<(), Error> {
    let public = exports.is_some();
    let mut pending = Vec::new();
    let mut queued = filled::<bool>(group.len())?;
    for (i, flag) in queued.iter_mut().enumerate() {
        push(&mut pending, i)?;
        *flag = true;
    }
    while let Some(i) = pending.pop() {
        // Opted-in opaque summaries were finalized by the defining pass.
        if exports.is_some_and(|syntax| syntax[i].opaque_equality.is_some()) {
            continue;
        }
        queued[i] = false;
        let item = &group[i];
        tx.charge(1 + item.arity() + item.constructors.len())?;
        let next = if public && item.visibility != TypeVisibility::Public {
            EqualitySummary::ineligible()
        } else {
            requirements(tx, item, |id| {
                if !id.same_group(item.id) {
                    return external[&id].equality;
                }
                let target = &group[id.ordinal as usize];
                if public {
                    &target.public_equality
                } else {
                    &target.equality
                }
            })?
        };
        let current = if public {
            &mut group[i].public_equality
        } else {
            &mut group[i].equality
        };
        if *current != next {
            *current = next;
            tx.charge(users[i].len())?;
            for &j in &users[i] {
                if !queued[j] {
                    push(&mut pending, j)?;
                    queued[j] = true;
                }
            }
        }
    }
    Ok(())
}

fn requirements<'a>(
    tx: &mut Transaction<'_>,
    item: &TypeDeclaration,
    summary: impl Fn(DeclarationId) -> &'a EqualitySummary,
) -> Result<EqualitySummary, Error> {
    let mut required = filled::<bool>(item.arity())?;
    let mut pending = Vec::new();
    for field in fields(item) {
        push(&mut pending, field.nodes.len() - 1)?;
        while let Some(index) = pending.pop() {
            let node = &field.nodes[index];
            tx.charge(1 + node.arguments.len())?;
            match node.kind {
                K::Variable(p) => required[p as usize] = true,
                K::Nominal(id) => {
                    let target = summary(id);
                    if !target.comparable {
                        return Ok(EqualitySummary::ineligible());
                    }
                    for &p in &target.parameters {
                        push(&mut pending, node.arguments[p as usize])?;
                    }
                }
                _ => {
                    for &child in &node.arguments {
                        push(&mut pending, child)?;
                    }
                }
            }
        }
    }
    let mut result = EqualitySummary::comparable();
    for (i, required) in required.into_iter().enumerate() {
        if required {
            push(&mut result.parameters, i as u32)?;
        }
    }
    Ok(result)
}

// Key constraints grow monotonically from map keys and constrained nominal
// arguments. Revisit only users of changed local declarations.
fn summarize_keys(
    tx: &mut Transaction<'_>,
    source: u32,
    group: &mut [TypeDeclaration],
    users: &[Vec<usize>],
    external: &External<'_>,
) -> Result<(), Failure> {
    // Propagation can reveal an earlier error after a later declaration.
    let mut invalid = None;
    let mut pending = Vec::new();
    let mut queued = filled::<bool>(group.len()).map_err(Resource)?;
    for (i, flag) in queued.iter_mut().enumerate() {
        push(&mut pending, i).map_err(Resource)?;
        *flag = true;
    }
    while let Some(i) = pending.pop() {
        queued[i] = false;
        tx.charge(1 + group[i].arity() + group[i].constructors.len())
            .map_err(Resource)?;
        let item = &group[i];
        let next = key_requirements(tx, &mut invalid, item, |id| {
            if !id.same_group(item.id) {
                let info = external[&id];
                (info.equality, info.keys)
            } else {
                let target = &group[id.ordinal as usize];
                (&target.equality, target.key_parameters.as_slice())
            }
        })?;
        if group[i].key_parameters != next {
            group[i].key_parameters = next;
            tx.charge(users[i].len()).map_err(Resource)?;
            for &j in &users[i] {
                if !queued[j] {
                    push(&mut pending, j).map_err(Resource)?;
                    queued[j] = true;
                }
            }
        }
    }
    if let Some(span) = invalid {
        return Err(Failure::Unsupported(Origin { source, span }));
    }
    // A caller can substitute an individual payload template without
    // instantiating the whole family. Preserve its parameter constraints,
    // including ones inherited through a nested nominal application.
    for item in group {
        if item.key_parameters.is_empty() {
            continue;
        }
        tx.charge(item.arity() + item.constructors.len())
            .map_err(Resource)?;
        let mut keyed = filled::<bool>(item.arity()).map_err(Resource)?;
        for &position in &item.key_parameters {
            keyed[position as usize] = true;
        }
        for ctor in &mut item.constructors {
            if let Some(field) = &mut ctor.payload {
                tx.charge(field.nodes.len()).map_err(Resource)?;
                for node in &mut field.nodes {
                    if let K::Variable(position) = node.kind {
                        node.key_parameter = keyed[position as usize];
                    }
                }
            }
        }
    }
    Ok(())
}

fn key_requirements<'a>(
    tx: &mut Transaction<'_>,
    invalid: &mut Option<Span>,
    item: &TypeDeclaration,
    summary: impl Fn(DeclarationId) -> (&'a EqualitySummary, &'a [u32]),
) -> Result<Vec<u32>, Failure> {
    let mut required = filled::<bool>(item.arity()).map_err(Resource)?;
    for field in fields(item) {
        // Templates are in postorder. A reverse pass sees every parent
        // before its children, including nested keys with shared requirements.
        tx.charge(field.nodes.len()).map_err(Resource)?;
        let mut keyed = filled::<bool>(field.nodes.len()).map_err(Resource)?;
        for (index, node) in field.nodes.iter().enumerate().rev() {
            tx.charge(node.arguments.len()).map_err(Resource)?;
            let needs_key = keyed[index];
            match node.kind {
                K::Variable(position) => required[position as usize] |= needs_key,
                K::Nominal(id) => {
                    let (equality, keys) = summary(id);
                    for &position in keys {
                        keyed[node.arguments[position as usize]] = true;
                    }
                    if needs_key {
                        if !equality.comparable {
                            if invalid
                                .as_ref()
                                .is_none_or(|first| node.span.start < first.start)
                            {
                                *invalid = Some(node.span.clone());
                            }
                            continue;
                        }
                        tx.charge(equality.parameters.len()).map_err(Resource)?;
                        for &position in &equality.parameters {
                            keyed[node.arguments[position as usize]] = true;
                        }
                    }
                }
                K::Map => {
                    keyed[node.arguments[0]] = true;
                    keyed[node.arguments[1]] |= needs_key;
                }
                K::Option | K::List | K::Pair | K::Tuple => {
                    if needs_key {
                        for &child in &node.arguments {
                            keyed[child] = true;
                        }
                    }
                }
                K::Unit | K::Bool | K::Integer(_) | K::String | K::Bytes => {}
            }
        }
    }
    let mut result = Vec::new();
    for (position, needed) in required.into_iter().enumerate() {
        if needed {
            push(&mut result, position as u32).map_err(Resource)?;
        }
    }
    Ok(result)
}
