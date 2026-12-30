//! A syntactic overapproximation of connectivity for a complete command.
//! Never reuse these decisions in an open environment. See the closure proof
//! in doc/glia/source-analysis.md. Checker::lookup resolves unqualified names
//! in lexical scope. Tables::qualified resolves qualified ordinary names.
use crate::types::{Error, Transaction};
use crate::{Definition, Expression, File, Parameter};

type Result<T> = std::result::Result<T, Error>;

struct Group {
    parent: usize,
    size: usize,
    blocked: bool,
}

fn root(tx: &mut Transaction<'_>, groups: &[Group], mut i: usize) -> Result<usize> {
    loop {
        tx.charge(1)?;
        let parent = groups[i].parent;
        if parent == i {
            return Ok(i);
        }
        i = parent;
    }
}

fn connect(tx: &mut Transaction<'_>, groups: &mut [Group], a: usize, b: usize) -> Result<()> {
    let (mut a, mut b) = (root(tx, groups, a)?, root(tx, groups, b)?);
    if a != b {
        if groups[a].size < groups[b].size {
            std::mem::swap(&mut a, &mut b);
        }
        groups[b].parent = a;
        groups[a].size += groups[b].size;
        groups[a].blocked |= groups[b].blocked;
    }
    Ok(())
}

// Equal spellings always agree. Colliding keys only add edges, including
// through shadowing and parameter names. No key authorizes a binding.
fn key(tx: &mut Transaction<'_>, name: &str) -> Result<u64> {
    let mut bytes = [0; 8];
    let len = name.len().min(bytes.len());
    tx.charge(len)?;
    bytes[..len].copy_from_slice(&name.as_bytes()[..len]);
    Ok(u64::from_be_bytes(bytes))
}

struct Provider {
    key: u64,
    index: usize,
    pinned: bool,
}

fn provider<'a>(
    tx: &mut Transaction<'_>,
    names: &'a [Provider],
    name: &str,
) -> Result<Option<&'a Provider>> {
    let key = key(tx, name)?;
    tx.charge(names.len().max(1).ilog2() as usize + 2)?;
    let first = names.partition_point(|p| p.key < key);
    Ok(names.get(first).filter(|p| p.key == key))
}

// The only recursive position is the argument. A later use as a value,
// callback or alias will block the whole component in the occurrence scan.
fn first_order(
    tx: &mut Transaction<'_>,
    names: &[Provider],
    index: usize,
    def: &Definition<'_>,
) -> Result<bool> {
    let param = match def.parameters {
        [Parameter::Unit(_)] => None,
        [Parameter::Bind(b)] => b.value.as_deref(),
        _ => return Ok(false),
    };
    let mut expr = def.body;
    loop {
        tx.charge(1)?;
        match expr.kind() {
            Expression::Integer(_)
            | Expression::Magnitude { .. }
            | Expression::String(_)
            | Expression::Bytes(_)
            | Expression::Unit => return Ok(true),
            Expression::Group(inner) => expr = inner,
            Expression::Name(name) => {
                tx.charge(name.member.value.len())?;
                return Ok(name.module.is_none() && param == Some(name.member.value.as_str()));
            }
            Expression::Apply(callee, args) => {
                let Expression::Name(name) = callee.kind() else {
                    return Ok(false);
                };
                let member = name.member.value.as_str();
                tx.charge(1 + member.len())?;
                if name.module.is_some()
                    || param == Some(member)
                    || args.iter().len() != 1
                    || !provider(tx, names, member)?.is_some_and(|p| p.index < index)
                {
                    return Ok(false);
                }
                expr = args.get(0).expect("one argument");
            }
            _ => return Ok(false),
        }
    }
}

pub(super) fn classify(tx: &mut Transaction<'_>, file: &File) -> Result<Vec<bool>> {
    let n = file.definitions().len();
    // Prepay three scratch entries per definition, the declaration passes
    // and fixed-width comparison sort. Source and token limits bound n.
    let levels = n.max(1).ilog2() as usize + 1;
    tx.charge(1 + n * (7 + levels))?;
    let mut groups = Vec::new();
    let mut names = Vec::new();
    let mut closed = Vec::new();
    groups.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
    names.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
    closed.try_reserve_exact(n).map_err(|_| Error::Allocation)?;

    let mut end = 0;
    for (index, def) in file.definitions().enumerate() {
        if def.span.start < end {
            return Ok(Vec::new());
        }
        end = def.span.end;
        groups.push(Group {
            parent: index,
            size: 1,
            blocked: false,
        });
        if let Some(name) = &def.binder.value {
            names.push(Provider {
                key: key(tx, name)?,
                index,
                pinned: def.pure.is_some(),
            });
        }
    }
    names.sort_unstable_by_key(|p| (p.key, p.index));
    // Keep the earliest possible provider and the union of pin flags.
    let mut first = 0;
    for i in 1..names.len() {
        if names[first].key == names[i].key {
            connect(tx, &mut groups, names[first].index, names[i].index)?;
            names[first].pinned |= names[i].pinned;
        } else {
            first = i;
        }
    }

    // Scan even rejected bodies. Nested uses, captures and delayed calls
    // must connect their providers before any decision becomes final.
    let mut expressions = file.expressions().peekable();
    for (i, def) in file.definitions().enumerate() {
        let mut blocked = !first_order(tx, &names, i, &def)?;
        while let Some(expr) = expressions.peek() {
            let span = expr.span();
            if span.start >= def.span.end {
                break;
            }
            tx.charge(1)?;
            if span.start < def.span.start || span.end > def.span.end {
                return Ok(Vec::new());
            }
            if let Expression::Name(name) = expr.kind() {
                if let Some(p) = provider(tx, &names, &name.member.value)? {
                    connect(tx, &mut groups, i, p.index)?;
                    blocked |= p.pinned;
                }
            }
            expressions.next();
        }
        let r = root(tx, &groups, i)?;
        groups[r].blocked |= blocked;
    }
    if expressions.next().is_some() {
        return Ok(Vec::new());
    }
    for i in 0..n {
        closed.push(!groups[root(tx, &groups, i)?].blocked);
    }
    Ok(closed)
}
