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
