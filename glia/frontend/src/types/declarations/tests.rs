use super::*;
use crate::{analysis::Failure, parse_file, types::Graph};

fn resolve(input: &str) -> Result<Vec<TypeDeclaration>, Failure> {
    let file = parse_file(input).unwrap();
    let mut graph = Graph::default();
    let mut work = 1_000_000;
    let mut tx = graph.begin(&mut work).unwrap();
    TypeDeclaration::resolve(&mut tx, 17, None, file.types(), |_, _| Ok(None))
}

#[test]
fn nested_applications_and_mutual_equality_converge_in_either_order() {
    let plan = "type plan<'a, 'b> { Batch bag<block<'a, 'b>> }";
    let block = "type block<'x, 'y> { Leaf 'y Next plan<'x, 'y> }";
    let bag = "type bag<'t> { Empty More ('t, bag<'t>) }";
    for input in [
        format!("{plan} {block} {bag}"),
        format!("{bag} {block} {plan}"),
    ] {
        let group = resolve(&input).unwrap();
        for declaration in &group {
            let position = if declaration.name == "bag" { 0 } else { 1 };
            assert_eq!(declaration.equality.parameters, [position]);
            assert!(declaration.equality.comparable);
        }
    }
}

#[test]
fn changed_arguments_only_fail_on_recursive_edges() {
    let prefix = "type marker<'x> { Mark } ";
    resolve(&format!("{prefix} type a<'x> {{ A marker<list<'x>> }}")).unwrap();
    for input in [
        "type a<'x> { A marker<a<list<'x>>> }",
        "type a<'x,'y> { A b<'x,'y> } type b<'x,'y> { B a<'y,'x> }",
        "type a<'x> { A b } type b { B a<i32> }",
    ] {
        assert!(matches!(
            resolve(&format!("{prefix}{input}")),
            Err(Failure::Unsupported(_))
        ));
    }
}

#[test]
fn imported_opaque_fields_block_only_stored_comparisons() {
    let owner = resolve("pub type opaque port { Port i32 } pub type host { Host port }").unwrap();
    for declaration in &owner {
        assert!(declaration.equality.comparable);
        assert!(!declaration.public_equality.comparable);
    }
    let file = parse_file("pub type marker<'x> { Mark } pub type a { A Net::host } pub type b { B marker<Net::port> }").unwrap();
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work).unwrap();
    let group = TypeDeclaration::resolve(&mut tx, 19, None, file.types(), |_, name| {
        Ok(owner.iter().find(|d| d.name == name.member.value))
    })
    .unwrap();
    assert!(!group[1].equality.comparable);
    assert!(group[2].public_equality.comparable);
}

#[test]
fn fresh_constructor_substitution_shares_repeated_parameters() {
    let group = resolve("type node<'x, 'y> { Node ('x, 'y, 'x, node<'x, 'y>) }").unwrap();
    let item = &group[0];
    let id = item.constructors[0].id;
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work).unwrap();
    let (a, payload) = item.instantiate(&mut tx, id).unwrap();
    let (b, _) = item.instantiate(&mut tx, id).unwrap();
    assert_ne!(a, b);
    let (_, Shape::Tuple(elements)) = tx.resolve(payload.unwrap()).unwrap() else {
        panic!()
    };
    let &[x, y, again, tail] = tx.graph().arguments(elements).unwrap() else {
        panic!()
    };
    assert_eq!(x, again);
    assert_ne!(x, y);
    let (
        _,
        Shape::Nominal {
            declaration,
            arguments,
        },
    ) = tx.resolve(tail).unwrap()
    else {
        panic!()
    };
    assert_eq!(declaration, item.id);
    assert_eq!(tx.graph().arguments(arguments).unwrap(), [x, y]);
}

#[test]
fn failed_groups_do_not_publish_partial_declarations() {
    for input in [
        "type ok { A } type broken { A }",
        "type ok { A } type ok { B }",
        "type ok { A } type broken<'x, 'x> { B }",
    ] {
        assert!(matches!(resolve(input), Err(Failure::DuplicateBinder(_))));
    }
    assert!(matches!(
        resolve("type t { A 'x }"),
        Err(Failure::Unresolved(_))
    ));
    assert!(matches!(
        resolve("type a { A b } type b<'x> { B }"),
        Err(Failure::Unsupported(_))
    ));
    assert!(matches!(
        resolve("pub type a { A b } type b { B }"),
        Err(Failure::Unsupported(_))
    ));
}

#[test]
fn exact_work_budget_for_mutual_resolution() {
    let source = "type a { A b } type b { B a C marker<i32> } type marker<'x> { Mark }";
    let file = parse_file(source).unwrap();
    let mut graph = Graph::default();
    let mut run = |work: &mut u32| {
        let mut tx = graph.begin(work).map_err(Failure::Resource)?;
        TypeDeclaration::resolve(&mut tx, 3, None, file.types(), |_, _| Ok(None))
    };
    let mut available = 100_000;
    let group = run(&mut available).unwrap();
    let mut exact = 100_000 - available;
    let mut short = exact - 1;
    assert_eq!(run(&mut short), Err(Failure::Resource(Error::WorkLimit)));
    assert_eq!(run(&mut exact).unwrap(), group);
    assert_eq!(exact, 0);
}

#[test]
fn deeply_nested_recursive_payload_resolves_and_instantiates_without_unfolding() {
    let source = format!(
        "type tree<'x> {{ Leaf 'x Branch {}tree<'x>{} }}",
        "list<".repeat(2048),
        ">".repeat(2048)
    );
    let group = resolve(&source).unwrap();
    let tree = &group[0];
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work).unwrap();
    let (_, payload) = tree.instantiate(&mut tx, tree.constructors[1].id).unwrap();
    let mut current = payload.unwrap();
    for _ in 0..2048 {
        let (_, Shape::List(inner)) = tx.resolve(current).unwrap() else {
            panic!()
        };
        current = inner;
    }
    assert!(
        matches!(tx.resolve(current).unwrap().1, Shape::Nominal { declaration, .. } if declaration == tree.id)
    );
}

#[test]
fn map_requires_two_arguments_and_preserves_key_value_order() {
    for source in ["type t { T map<i32> }", "type t { T map<i32, i32, i32> }"] {
        assert!(matches!(resolve(source), Err(Failure::Unsupported(_))));
    }
    let group = resolve("type pairmap<'k, 'v> { M map<'k, 'v> }").unwrap();
    let item = &group[0];
    assert_eq!(item.key_parameters, [0]);
    assert_eq!(item.equality.parameters, [0, 1]);
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work).unwrap();
    let (nominal, payload) = item.instantiate(&mut tx, item.constructors[0].id).unwrap();
    let (_, Shape::Nominal { arguments, .. }) = tx.resolve(nominal).unwrap() else {
        panic!()
    };
    let arguments = tx.graph().arguments(arguments).unwrap().to_vec();
    let (_, Shape::Map(key, value)) = tx.resolve(payload.unwrap()).unwrap() else {
        panic!()
    };
    assert_eq!(key, arguments[0]);
    assert_eq!(value, arguments[1]);
    assert_ne!(arguments[0], arguments[1]);
}

#[test]
fn map_key_parameters_follow_keys_and_constrained_nominals() {
    let group = resolve(
        "type marker<'x> { Mark } \
         type box<'x> { Box 'x } \
         type table<'k, 'v> { Table map<'k, 'v> } \
         type wrap<'a> { Wrap table<'a, 'a> } \
         type nested<'a, 'b> { N map<map<'a, 'b>, i32> } \
         type ignored<'a, 'b> { I map<marker<'a>, box<'b>> } \
         type keyed<'a> { Key map<box<'a>, i32> }",
    )
    .unwrap();
    let keys = |name: &str| {
        group
            .iter()
            .find(|item| item.name == name)
            .unwrap()
            .key_parameters
            .clone()
    };
    assert!(keys("marker").is_empty());
    assert!(keys("box").is_empty());
    assert_eq!(keys("table"), [0]);
    assert_eq!(keys("wrap"), [0]);
    assert_eq!(keys("nested"), [0, 1]);
    assert!(keys("ignored").is_empty());
    assert_eq!(keys("keyed"), [0]);
}

#[test]
fn map_key_constraints_propagate_through_recursive_groups() {
    let outer = "type outer<'a> { O inner<'a> } ";
    let inner = "type inner<'a> { I map<'a, i32> Back outer<'a> }";
    for input in [format!("{outer}{inner}"), format!("{inner}{outer}")] {
        let group = resolve(&input).unwrap();
        for declaration in &group {
            assert_eq!(declaration.key_parameters, [0]);
        }
    }
}

#[test]
fn map_keys_reject_external_opaque_and_propagate_external_constraints() {
    let owner = resolve(
        "pub type opaque port { Port i32 } \
         pub type holder<'x> { Holder map<'x, i32> } \
         pub type host { Host map<port, i32> }",
    )
    .unwrap();
    assert!(owner[0].equality.comparable);
    assert!(!owner[0].public_equality.comparable);
    assert_eq!(owner[1].key_parameters, [0]);
    assert!(owner[2].equality.comparable);
    assert!(!owner[2].public_equality.comparable);
    assert!(owner[2].key_parameters.is_empty());
    let resolve_with = |source: &str| {
        let file = parse_file(source).unwrap();
        let mut graph = Graph::default();
        let mut work = 100_000;
        let mut tx = graph.begin(&mut work).unwrap();
        TypeDeclaration::resolve(&mut tx, 19, None, file.types(), |_, name| {
            Ok(owner.iter().find(|d| d.name == name.member.value))
        })
    };
    for source in [
        "type bad { B map<Net::port, i32> }",
        "type bad { B map<Net::host, i32> }",
        "type bad { B Net::holder<Net::port> }",
        "type bad { B Net::holder<list<Net::port>> }",
        "type bad { First i32 Second map<Net::port, i32> }",
    ] {
        assert!(matches!(resolve_with(source), Err(Failure::Unsupported(_))));
    }
    let group =
        resolve_with("type client<'x> { C Net::holder<'x> D map<Net::holder<'x>, i32> }").unwrap();
    assert_eq!(group[0].key_parameters, [0]);
}

#[test]
fn nullary_constructors_still_require_fresh_key_parameters() {
    let group = resolve("type keyed<'a, 'k> { Empty Full map<'k, i32> }").unwrap();
    let item = &group[0];
    assert_eq!(item.key_parameters, [1]);
    {
        let mut graph = Graph::default();
        let mut work = 10_000;
        let mut tx = graph.begin(&mut work).unwrap();
        let (nominal, payload) = item.instantiate(&mut tx, item.constructors[0].id).unwrap();
        assert!(payload.is_none());
        let (_, Shape::Nominal { arguments, .. }) = tx.resolve(nominal).unwrap() else {
            panic!()
        };
        let fresh = tx.graph().arguments(arguments).unwrap().to_vec();
        assert_eq!(fresh.len(), 2);
        let bad_id = DeclarationId::new(99, 0);
        let bad = tx.alloc_nominal(bad_id, &[]).unwrap();
        tx.unify(fresh[1], bad, 0..1).unwrap();
        let ineligible = EqualitySummary::ineligible();
        assert!(!tx
            .check_equality(|id, _| Ok((id == bad_id).then_some(&ineligible)))
            .unwrap());
    }
    let mut broken = item.clone();
    broken.key_parameters = vec![2];
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work).unwrap();
    assert_eq!(
        broken.instantiate(&mut tx, broken.constructors[0].id),
        Err(Error::InvalidHandle)
    );
}

#[test]
fn invalid_keys_report_the_first_source_occurrence_after_propagation() {
    let owner = resolve("pub type opaque port { Port i32 }").unwrap();
    let source = "type bad { B (map<Net::port,i32>, map<Net::port,bool>) }
        type later { C map<Net::port, string> }";
    let file = parse_file(source).unwrap();
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work).unwrap();
    let Err(Failure::Unsupported(site)) =
        TypeDeclaration::resolve(&mut tx, 19, None, file.types(), |_, name| {
            Ok((name.member.value == "port").then_some(&owner[0]))
        })
    else {
        panic!()
    };
    assert_eq!(site.span.start, source.find("Net::port").unwrap());
}

#[test]
fn opaque_equality_is_contextual_and_exports_only_stored_requirements() {
    let source = "pub type opaque(eq) eq<'k,'v> { Box rep<'k,'v> }
                  type rep<'k,'v> { End More ('v, rep<'k,'v>) }
                  pub type view<'a,'b> { View eq<'a,'b> }";
    crate::parse_phrase(source).unwrap();
    let group = resolve(source).unwrap();
    assert_eq!(group[0].visibility, TypeVisibility::Opaque);
    assert_eq!(group[0].public_equality, group[0].equality);
    assert_eq!(group[0].public_equality.parameters, [1]);
    assert!(!group[1].public_equality.comparable);
    assert_eq!(group[2].public_equality, group[0].public_equality);
    for input in ["pub type opaque eq { Eq i32 }", "let eq x = x"] {
        parse_file(input).unwrap();
        crate::parse_phrase(input).unwrap();
    }
    for option in ["hash", "eq,hash", "eq,eq", ""] {
        let input = format!("pub type opaque({option}) t {{ T }}");
        assert!(parse_file(&input).is_err());
        assert!(crate::parse_phrase(&input).is_err());
    }
}

#[test]
fn public_map_allocation_and_template_substitution_require_eligible_keys() {
    let group = resolve("type table<'k> { Table map<'k, i32> } type outer<'k> { Outer table<'k> }")
        .unwrap();
    for template in
        std::iter::once(None).chain(group.iter().map(|d| d.constructors[0].payload.as_ref()))
    {
        let mut graph = Graph::default();
        let mut work = 10_000;
        let mut tx = graph.begin(&mut work).unwrap();
        let unit = tx.alloc(Shape::Unit).unwrap();
        let latent = tx.unknown().unwrap();
        let key = tx
            .alloc(Shape::Arrow {
                argument: unit,
                result: unit,
                latent,
            })
            .unwrap();
        if let Some(template) = template {
            template.instantiate(&mut tx, &[key]).unwrap();
        } else {
            tx.alloc(Shape::Map(key, unit)).unwrap();
        }
        assert!(!tx.check_equality(|_, _| Ok(None)).unwrap());
        assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    }
}

#[test]
fn substitution_rechecks_a_merged_parameter_under_client_visibility() {
    let group = resolve("pub type opaque t { T } type table<'k> { Table map<'k, i32> }").unwrap();
    let owner = &group[0];
    let template = group[1].constructors[0].payload.as_ref().unwrap();
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work).unwrap();
    let opaque = tx.alloc_nominal(owner.id, &[]).unwrap();
    let key = tx.fresh_key().unwrap();
    tx.unify(opaque, key, 0..1).unwrap();
    assert!(tx.check_equality(|_, _| Ok(Some(&owner.equality))).unwrap());
    template.instantiate(&mut tx, &[key]).unwrap();
    assert!(!tx
        .check_equality(|_, _| Ok(Some(&owner.public_equality)))
        .unwrap());
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));
}
