//! Executable fixture for authenticated snapshot resolution, source evidence,
//! compiler/shell parity and retained session bindings across a generation
//! switch. Dependency discovery here is fixture-only until module/import syntax
//! is reviewed; the resolver itself accepts caller-supplied edges.

use glia_frontend::analysis::session::{Rejected, Session};
use glia_frontend::types::BindingId;
use glia_frontend::{parse_file, parse_phrase, Expression, Phrase};
use glia_library::{
    Dependency, Digest, DigestAlgorithm, Module, ResolveError, ResolvedGraph, Snapshot,
    SnapshotError, SnapshotIdentity, SourceFile, SourceSite,
};

fn file(path: &str, source: &str) -> SourceFile {
    use sha2::{Digest as _, Sha256};
    SourceFile::new(
        path,
        Digest::sha256(Sha256::digest(source.as_bytes()).into()),
        source.as_bytes().to_vec(),
    )
}

fn snapshot(root: &str, leaf: &str) -> Snapshot {
    let identity = SnapshotIdentity {
        root: root.into(),
        descriptor: format!("descriptor-{root}"),
        inventory: format!("inventory-{root}"),
        profile: "synthetic-v1".into(),
    };
    Snapshot::new(
        identity,
        "Prelude",
        vec![
            (
                "Consumer".into(),
                vec![file("lib/consumer.glia", "let use = Leaf::value\n")],
            ),
            ("Core".into(), vec![file("lib/core.glia", "let one = 1\n")]),
            (
                "Leaf".into(),
                vec![file(
                    "lib/leaf.glia",
                    &format!("let value = Prelude::identity {leaf}\n"),
                )],
            ),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", "let identity x = x\n")],
            ),
            (
                "Sample".into(),
                vec![file("lib/sample.glia", "let sample x = x\n")],
            ),
        ],
    )
    .unwrap()
}

fn scan(module: &Module) -> Vec<Dependency> {
    let mut dependencies = Vec::new();
    for source in module.sources() {
        let text = std::str::from_utf8(source.bytes).expect("UTF-8 fixture");
        let parsed = parse_file(text).expect("fixture parse");
        for definition in parsed.definitions() {
            let mut stack = vec![definition.body];
            while let Some(expr) = stack.pop() {
                match expr.kind() {
                    Expression::Name(name) => {
                        collect_name(source.module, source.path, name, &mut dependencies)
                    }
                    Expression::Perform(name, argument) => {
                        collect_name(source.module, source.path, name, &mut dependencies);
                        stack.push(argument);
                    }
                    Expression::Group(child) | Expression::Negate(_, child) => stack.push(child),
                    Expression::Compare(left, _, right)
                    | Expression::ShortCircuit(left, _, right) => {
                        stack.push(right);
                        stack.push(left);
                    }
                    Expression::If(condition, when_true, when_false) => {
                        stack.push(when_false);
                        stack.push(when_true);
                        stack.push(condition);
                    }
                    Expression::Pair(left, right) => {
                        stack.push(right);
                        stack.push(left);
                    }
                    Expression::Let(binding, tail) => {
                        stack.push(tail);
                        stack.push(binding.body);
                    }
                    Expression::Func(_, body) => stack.push(body),
                    Expression::Apply(callee, arguments) => {
                        stack.push(callee);
                        stack.extend(arguments.iter());
                    }
                    Expression::Infix(first, terms) => {
                        stack.push(first);
                        stack.extend(terms.iter().map(|(_, term)| term));
                    }
                    Expression::Pipe(first, stages) => {
                        stack.push(first);
                        stack.extend(stages.iter().map(|(_, stage)| stage));
                    }
                    Expression::Map(entries) => {
                        stack.extend(entries.iter().map(|entry| entry.value));
                    }
                    Expression::List(arguments, spread) => {
                        stack.extend(arguments.iter());
                        if let Some(spread) = spread {
                            stack.push(spread);
                        }
                    }
                    Expression::OptionNone => {}
                    Expression::OptionSome(inner) => stack.push(inner),
                    Expression::Match(subject, arms) => {
                        stack.push(subject);
                        stack.extend(arms.iter().map(|(_, arm)| arm));
                    }
                    Expression::Destructure(_, value, body) => {
                        stack.push(body);
                        stack.push(value);
                    }
                    Expression::Integer(_)
                    | Expression::Bool(_)
                    | Expression::String(_)
                    | Expression::Unit => {}
                }
            }
        }
    }
    dependencies
}

fn collect_name(
    module: &str,
    path: &str,
    name: &glia_frontend::Name,
    dependencies: &mut Vec<Dependency>,
) {
    let Some(namespace) = &name.module else {
        return;
    };
    let site = SourceSite::new(path, namespace.span.start..name.member.span.end);
    dependencies.push(Dependency::new(module, namespace.value.clone(), Some(site)));
}

fn resolve(snapshot: &Snapshot) -> ResolvedGraph<'_> {
    let dependencies: Vec<_> = snapshot.modules().flat_map(scan).collect();
    snapshot.resolve("synthetic-v1", &dependencies).unwrap()
}

struct Observation {
    module: glia_library::ModuleIdentity,
    path: String,
    digest: Digest,
    binder: String,
    span: glia_frontend::Span,
    declaration: glia_frontend::Span,
}

fn compiler_observe(graph: &ResolvedGraph<'_>) -> Vec<Observation> {
    let mut observations = Vec::new();
    for module in graph.modules() {
        for source in module.sources() {
            let text = std::str::from_utf8(source.bytes).unwrap();
            let parsed = parse_file(text).unwrap();
            let definition = parsed.definitions().next().unwrap();
            assert_eq!(parsed.definitions().count(), 1);
            observations.push(Observation {
                module: module.identity().clone(),
                path: source.path.into(),
                digest: source.digest,
                binder: definition.binder.value.clone().unwrap(),
                span: definition.binder.span.clone(),
                declaration: definition.span,
            });
        }
    }
    observations
}

fn shell_observe(graph: &ResolvedGraph<'_>) -> Vec<Observation> {
    let mut observations = Vec::new();
    for module in graph.modules() {
        for source in module.sources() {
            let text = std::str::from_utf8(source.bytes).unwrap();
            let parsed = parse_phrase(text).unwrap();
            let Phrase::Definition(definition) = parsed.root() else {
                panic!("expected one definition phrase");
            };
            observations.push(Observation {
                module: module.identity().clone(),
                path: source.path.into(),
                digest: source.digest,
                binder: definition.binder.value.clone().unwrap(),
                span: definition.binder.span.clone(),
                declaration: definition.span,
            });
        }
    }
    observations
}

fn assert_same_observation(left: &[Observation], right: &[Observation]) {
    assert_eq!(left.len(), right.len());
    for (a, b) in left.iter().zip(right) {
        assert_eq!(a.module, b.module);
        assert_eq!(a.path, b.path);
        assert_eq!(a.digest, b.digest);
        assert_eq!(a.binder, b.binder);
        assert_eq!(a.span, b.span);
        assert_eq!(a.declaration, b.declaration);
    }
}

#[test]
fn compiler_and_shell_resolve_identical_graphs_and_declarations() {
    let a = snapshot("root-a", "1");
    let first = resolve(&a);
    let second = resolve(&a);
    assert_eq!(first, second);
    let names: Vec<_> = first.modules().map(Module::name).collect();
    assert_eq!(names, ["Core", "Prelude", "Leaf", "Consumer", "Sample"]);
    let compiler = compiler_observe(&first);
    let shell = shell_observe(&first);
    assert_same_observation(&compiler, &shell);
    assert_eq!(compiler.len(), 5);
    assert_eq!(first.identity().profile, "synthetic-v1");
    assert_eq!(first.prelude(), "Prelude");
    let leaf = first.source("Leaf", "lib/leaf.glia").unwrap();
    assert_eq!(leaf.bytes, b"let value = Prelude::identity 1\n");
    assert_eq!(leaf.identity, a.identity());
    assert_eq!(leaf.digest.spec(), DigestAlgorithm::Sha256V1);
    assert_eq!(leaf.digest.version(), 1);
}

#[test]
fn parsed_source_distinct_dependency_sites_are_sorted_and_duplicates_rejected() {
    let snapshot = Snapshot::new(
        SnapshotIdentity {
            root: "root-sites".into(),
            descriptor: "descriptor-sites".into(),
            inventory: "inventory-sites".into(),
            profile: "synthetic-v1".into(),
        },
        "Prelude",
        vec![
            (
                "Consumer".into(),
                vec![file(
                    "lib/consumer.glia",
                    "let a = Leaf::value\nlet b = Leaf::value\n",
                )],
            ),
            (
                "Leaf".into(),
                vec![file("lib/leaf.glia", "let value = 1\n")],
            ),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", "let identity x = x\n")],
            ),
        ],
    )
    .unwrap();
    let dependencies: Vec<_> = snapshot.modules().flat_map(scan).collect();
    assert_eq!(dependencies.len(), 2);
    let graph = snapshot.resolve("synthetic-v1", &dependencies).unwrap();
    let sites: Vec<_> = graph
        .dependencies()
        .map(|dependency| dependency.site.clone().unwrap())
        .collect();
    assert_eq!(sites.len(), 2);
    assert_eq!(sites[0], SourceSite::new("lib/consumer.glia", 8..19));
    assert_eq!(sites[1], SourceSite::new("lib/consumer.glia", 28..39));
    let mut reversed = dependencies.clone();
    reversed.reverse();
    assert_eq!(snapshot.resolve("synthetic-v1", &reversed).unwrap(), graph);
    let duplicate = dependencies[0].clone();
    let error = snapshot
        .resolve("synthetic-v1", &[duplicate.clone(), duplicate])
        .unwrap_err();
    assert!(matches!(error, ResolveError::DuplicateDependency { .. }));
}

#[test]
fn parsed_source_missing_dependency_and_cycle_errors_include_sites() {
    let missing = Snapshot::new(
        SnapshotIdentity {
            root: "root-missing".into(),
            descriptor: "descriptor-missing".into(),
            inventory: "inventory-missing".into(),
            profile: "synthetic-v1".into(),
        },
        "Prelude",
        vec![
            (
                "Broken".into(),
                vec![file("lib/broken.glia", "let broken = Absent::value\n")],
            ),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", "let identity x = x\n")],
            ),
        ],
    )
    .unwrap();
    let dependencies: Vec<_> = missing.modules().flat_map(scan).collect();
    let error = missing.resolve("synthetic-v1", &dependencies).unwrap_err();
    assert_eq!(
        error,
        ResolveError::MissingDependency {
            from: "Broken".into(),
            dependency: "Absent".into(),
            site: Some(SourceSite::new("lib/broken.glia", 13..26)),
        }
    );
    assert!(error.to_string().contains("lib/broken.glia:13..26"));

    let cycle = Snapshot::new(
        SnapshotIdentity {
            root: "root-cycle".into(),
            descriptor: "descriptor-cycle".into(),
            inventory: "inventory-cycle".into(),
            profile: "synthetic-v1".into(),
        },
        "Prelude",
        vec![
            ("A".into(), vec![file("lib/a.glia", "let a = B::value\n")]),
            ("B".into(), vec![file("lib/b.glia", "let b = C::value\n")]),
            ("C".into(), vec![file("lib/c.glia", "let c = A::value\n")]),
            (
                "Prelude".into(),
                vec![file("lib/prelude.glia", "let identity x = x\n")],
            ),
        ],
    )
    .unwrap();
    let dependencies: Vec<_> = cycle.modules().flat_map(scan).collect();
    let error = cycle.resolve("synthetic-v1", &dependencies).unwrap_err();
    assert!(matches!(error, ResolveError::Cycle { ref path } if path.len() == 3));
    let text = error.to_string();
    assert!(text.contains("lib/a.glia:8..16"), "{text}");
    assert!(text.contains("lib/b.glia:8..16"), "{text}");
    assert!(text.contains("lib/c.glia:8..16"), "{text}");
}

fn publish_definition(
    session: &mut Session<()>,
    source: &str,
    revision: u32,
    observe: impl FnOnce(&glia_frontend::analysis::session::Checked<'_, ()>) -> Result<(), ()>,
) -> Result<BindingId, ()> {
    let parsed = parse_phrase(source).map_err(|_| ())?;
    let mut work = 1 << 20;
    let prepared = session
        .prepare(&parsed, revision, &mut work, |view, _| {
            observe(view)?;
            Ok::<_, ()>(view.target)
        })
        .map_err(|rejected| match rejected {
            Rejected::Check(_) | Rejected::Admission(()) => (),
        })?;
    let (target, evaluation) = prepared.begin_evaluation();
    let id = evaluation.publish(()).map_err(|_| ())?;
    assert_eq!(target, Some(id));
    Ok(id)
}

#[test]
fn previous_binding_identity_survives_generation_change_between_shell_phrases() {
    let a = snapshot("root-a", "1");
    let b = snapshot("root-b", "2");
    let graph_a = resolve(&a);
    let observation_a = compiler_observe(&graph_a);
    let mut session: Session<()> = Session::default();

    let x_id = publish_definition(&mut session, "let x = 21", 1, |_| Ok(())).unwrap();
    let graph_b = resolve(&b);
    assert_ne!(graph_a.identity(), graph_b.identity());
    assert_ne!(
        graph_a.module("Leaf").unwrap().identity(),
        graph_b.module("Leaf").unwrap().identity()
    );
    assert_ne!(graph_a.identity().root, graph_b.identity().root);
    assert_eq!(
        graph_a.source("Leaf", "lib/leaf.glia").unwrap().bytes,
        b"let value = Prelude::identity 1\n"
    );
    assert_eq!(
        graph_b.source("Leaf", "lib/leaf.glia").unwrap().bytes,
        b"let value = Prelude::identity 2\n"
    );
    assert_same_observation(&observation_a, &compiler_observe(&graph_a));

    let mut referenced = None;
    let y_id = publish_definition(&mut session, "let y = x", 2, |view| {
        let Phrase::Definition(definition) = view.parsed.root() else {
            return Err(());
        };
        let fact = view.fact(definition.body).ok_or(())?;
        let instance = view
            .graph
            .instance(fact.reference.ok_or(())?)
            .map_err(|_| ())?;
        referenced = Some(instance.binding);
        Ok(())
    })
    .unwrap();
    assert_eq!(referenced, Some(x_id));
    assert_ne!(y_id, x_id);

    let parsed = parse_phrase("x").unwrap();
    let Phrase::Expression(expression) = parsed.root() else {
        panic!("expected expression");
    };
    let mut work = 1 << 20;
    let prepared = session
        .prepare(&parsed, 3, &mut work, |view, _| {
            let fact = view.fact(expression).ok_or(())?;
            let instance = view
                .graph
                .instance(fact.reference.ok_or(())?)
                .map_err(|_| ())?;
            assert_eq!(instance.binding, x_id);
            Ok::<_, ()>(view.target)
        })
        .unwrap();
    let (target, evaluation) = prepared.begin_evaluation();
    assert!(target.is_none());
    drop(evaluation);

    assert_eq!(
        graph_b.source("Leaf", "lib/leaf.glia").unwrap().bytes,
        b"let value = Prelude::identity 2\n"
    );
    assert_same_observation(&observation_a, &compiler_observe(&graph_a));
}

#[test]
fn duplicate_identity_and_signed_source_controls_are_rejected() {
    let identity = SnapshotIdentity {
        root: "root-duplicate".into(),
        descriptor: "descriptor-duplicate".into(),
        inventory: "inventory-duplicate".into(),
        profile: "synthetic-v1".into(),
    };
    let modules = vec![
        (
            "Leaf".to_owned(),
            vec![file("lib/a.glia", "let value = 1\n")],
        ),
        (
            "Leaf".to_owned(),
            vec![file("lib/b.glia", "let value = 2\n")],
        ),
    ];
    assert_eq!(
        Snapshot::new(identity.clone(), "Leaf", modules).unwrap_err(),
        SnapshotError::DuplicateIdentity {
            name: "Leaf".into(),
            first_path: "lib/a.glia".into(),
            second_path: "lib/b.glia".into(),
        }
    );
    let modules = vec![
        ("A".to_owned(), vec![file("lib/shared.glia", "let a = 1\n")]),
        (
            "Prelude".to_owned(),
            vec![file("lib/shared.glia", "let identity x = x\n")],
        ),
    ];
    assert_eq!(
        Snapshot::new(identity, "Prelude", modules).unwrap_err(),
        SnapshotError::DuplicateSource {
            path: "lib/shared.glia".into(),
            first_module: "A".into(),
            second_module: "Prelude".into(),
        }
    );
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    snapshot: SnapshotIdentity,
    prelude: String,
    sources: Vec<(String, String, Digest, usize)>,
}

fn cache_key(graph: &ResolvedGraph<'_>) -> CacheKey {
    let mut sources = Vec::new();
    for module in graph.modules() {
        for source in module.sources() {
            sources.push((
                source.module.into(),
                source.path.into(),
                source.digest,
                source.bytes.len(),
            ));
        }
    }
    CacheKey {
        snapshot: graph.identity().clone(),
        prelude: graph.prelude().into(),
        sources,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CacheError {
    NoEntry,
    RetiredSnapshot,
    SnapshotMismatch,
    EvidenceMismatch,
}

struct CachedCompilation {
    key: CacheKey,
    artifact: &'static str,
}

fn cached<'a>(
    cache: &'a [CachedCompilation],
    requested: &CacheKey,
    retained: Option<&Snapshot>,
    evidence: Option<&ResolvedGraph<'_>>,
) -> Result<&'a str, CacheError> {
    let entry = cache
        .iter()
        .find(|entry| entry.key == *requested)
        .ok_or(CacheError::NoEntry)?;
    let Some(retained) = retained else {
        return Err(CacheError::RetiredSnapshot);
    };
    if retained.identity() != &entry.key.snapshot {
        return Err(CacheError::SnapshotMismatch);
    }
    if let Some(evidence) = evidence {
        if cache_key(evidence) != entry.key {
            return Err(CacheError::EvidenceMismatch);
        }
    }
    Ok(entry.artifact)
}

#[test]
fn cache_and_evidence_fail_closed_across_generations_and_retirement() {
    let a = snapshot("root-a", "1");
    let b = snapshot("root-b", "2");
    let graph_a = resolve(&a);
    let graph_b = resolve(&b);
    let key_a = cache_key(&graph_a);
    let key_b = cache_key(&graph_b);
    assert_ne!(key_a, key_b);
    assert_ne!(
        graph_a.source("Leaf", "lib/leaf.glia").unwrap().digest,
        graph_b.source("Leaf", "lib/leaf.glia").unwrap().digest
    );
    let cache = vec![
        CachedCompilation {
            key: key_a.clone(),
            artifact: "artifact-a",
        },
        CachedCompilation {
            key: key_b.clone(),
            artifact: "artifact-b",
        },
    ];
    assert_eq!(
        cached(&cache, &key_a, Some(&a), Some(&graph_a)),
        Ok("artifact-a")
    );
    assert_eq!(
        cached(&cache, &key_b, Some(&b), Some(&graph_b)),
        Ok("artifact-b")
    );
    // Without retained owned bytes, a retired snapshot cannot be re-resolved
    // or silently mapped to the current generation's cached artifact.
    assert_eq!(
        cached(&cache, &key_a, None, None),
        Err(CacheError::RetiredSnapshot)
    );
    assert_eq!(
        cached(&cache, &key_b, None, None),
        Err(CacheError::RetiredSnapshot)
    );
    assert_eq!(
        cached(&cache, &key_b, Some(&a), Some(&graph_b)),
        Err(CacheError::SnapshotMismatch)
    );
    assert_eq!(
        cached(&cache, &key_a, Some(&a), Some(&graph_b)),
        Err(CacheError::EvidenceMismatch)
    );
}
