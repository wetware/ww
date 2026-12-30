//! Frontend-only cases. Use the same module discovery, interface projection
//! and command checker as other source programs. No evaluator is required.
use glia_frontend::{
    analysis::{analyze_sources_with_graph, Failure, Retention, SourceAnalysis, SourceSelection},
    source::{resolve_modules, Module, ResolveError, SourceLimits, SourceTable},
    types::Planning,
};

fn load<'a>(
    library: &'a [(&'a str, &'a str)],
) -> impl FnMut(&str, usize) -> Result<Option<Module>, ()> + 'a {
    move |name, _| {
        Ok(library
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, text)| {
                Module::new(
                    name,
                    format!("lib/{}.glia", name.to_ascii_lowercase()),
                    *text,
                )
                .unwrap()
            }))
    }
}

fn check(library: &[(&str, &str)], program: &str) -> Result<(), Box<Failure>> {
    let mut sources = SourceTable::new(SourceLimits::new(16, 4096, 32768));
    let command = sources.push(program).unwrap();
    let graph = resolve_modules(&mut sources, &[command], load(library)).unwrap();
    let run = |planning| {
        let config = SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        };
        analyze_sources_with_graph(&sources, &graph, config, &mut (1 << 22))
            .map(drop)
            .map_err(Box::new)
    };
    let result = run(Planning::Guarded);
    assert_eq!(result, run(Planning::Full), "{program}");
    result
}

const NET: &str = "
    pub type opaque port { Port i32 }
    pub type host { Host port }
    pub let create n = Port n
    pub let read p = match p { case Port n -> n }
    pub let same a b = create a == create b
    let hidden = 80
";

#[test]
fn owner_can_match_and_compare_opaque_values_clients_can_only_use_public_operations() {
    let library = [("Net", NET)];
    check(
        &library,
        "
        type connection { Open Net::port }
        let unpack x = match x { case Open p -> Net::read p }
        let main () = let _ = unpack (Open (Net::create 80)) in ()
    ",
    )
    .unwrap();
    for expression in [
        "Net::hidden",
        "Net::Port 80",
        "match Net::create 80 { case Net::Port n -> n }",
        "Net::create 80 == Net::create 81",
        "Net::Host (Net::create 80) == Net::Host (Net::create 81)",
    ] {
        let program = format!("let main () = let _ = {expression} in ()");
        let failure = check(&library, &program).unwrap_err();
        assert!(
            matches!(*failure, Failure::Unresolved(_) | Failure::Unsupported(_)),
            "{expression}: {failure:?}"
        );
    }
}

#[test]
fn private_types_cannot_escape_through_signatures_or_public_fields() {
    for declaration in [
        "pub let expose n = Secret n",
        "pub type exposed { Expose secret }",
    ] {
        let text = format!("type secret {{ Secret i32 }} {declaration} pub let ok = 0");
        let failure =
            check(&[("Store", &text)], "let main () = let _ = Store::ok in ()").unwrap_err();
        assert!(matches!(*failure, Failure::Unsupported(_)), "{failure:?}");
    }
}

#[test]
fn dependencies_can_appear_exclusively_in_fields_or_patterns() {
    let library = [("Bag", "pub type bag<'a> { Empty More ('a, bag<'a>) }")];
    check(
        &library,
        "type plan<'x> { Run 'x Batch Bag::bag<plan<'x>> } let main () = ()",
    )
    .unwrap();
    check(
        &library,
        "
        let empty b = match b { case Bag::Empty -> true case Bag::More _ -> false }
        let main () = ()
    ",
    )
    .unwrap();
    let failure = check(
        &library,
        "
        let empty b = match b { case Bag::Empty -> true case More _ -> false }
        let main () = ()
    ",
    )
    .unwrap_err();
    assert!(matches!(*failure, Failure::Unresolved(_)), "{failure:?}");
}

#[test]
fn type_only_dependency_cycles_fail_during_discovery() {
    let library = [
        ("Left", "pub type left { L Right::right }"),
        ("Right", "pub type right { R Left::left }"),
    ];
    let mut sources = SourceTable::new(SourceLimits::new(16, 4096, 32768));
    let command = sources
        .push("type root { Root Left::left } let main () = ()")
        .unwrap();
    assert!(matches!(
        resolve_modules(&mut sources, &[command], load(&library)),
        Err(ResolveError::Cycle(_))
    ));
}

#[test]
fn diamond_consumers_share_one_declaration_without_importing_constructor_names() {
    let library = [
        ("Core", "pub type token { Token i32 }"),
        ("Left", "pub let make x = Core::Token x"),
        ("Right", "pub let make x = Core::Token x"),
    ];
    check(
        &library,
        "let main () = let _ = Left::make 1 == Right::make 2 in ()",
    )
    .unwrap();
    let failure = check(
        &library,
        "let main () = match Left::make 1 { case Token x -> () }",
    )
    .unwrap_err();
    assert!(matches!(*failure, Failure::Unresolved(_)), "{failure:?}");

    let unrelated = [
        ("Left", "pub type token { Token i32 }"),
        ("Right", "pub type token { Token i32 }"),
    ];
    let failure = check(
        &unrelated,
        "let main () = match Left::Token 1 { case Right::Token x -> () }",
    )
    .unwrap_err();
    assert!(matches!(*failure, Failure::Mismatch { .. }), "{failure:?}");
}

#[test]
fn generic_equality_survives_interface_copy_and_reexport() {
    let library = [
        ("Eq", "pub let same x y = x == y"),
        ("Relay", "pub let compare x y = Eq::same x y"),
        ("Data", "pub type box<'x> { Box 'x }"),
    ];
    check(
        &library,
        "
        let main () =
          let _ = Relay::compare (Data::Box 1) (Data::Box 2) in
          let _ = Relay::compare true false in ()
    ",
    )
    .unwrap();
    let failure = check(
        &library,
        "
        let f x = x
        let main () = let _ = Relay::compare (Data::Box f) (Data::Box f) in ()
    ",
    )
    .unwrap_err();
    assert!(matches!(*failure, Failure::Unsupported(_)), "{failure:?}");
}

#[test]
fn captured_weak_variable_is_not_an_exported_parameter() {
    let source =
        "pub type pair<'a> { P ('a,'a) } let id x = x let weak = id [] pub let pair = P ([], weak)";
    let result = check(
        &[("Store", source)],
        "let main () = let _ = Store::pair in ()",
    );
    assert!(
        matches!(result.as_ref(), Err(e) if matches!(**e, Failure::Unsupported(_))),
        "{result:?}"
    );
}

#[test]
fn captured_callback_row_is_not_an_exported_parameter() {
    let source = "
        type pair<'a> { P ('a,'a) }
        let id x = x
        let weak = id []
        pub let apply g = let n = g 1 + 1 in let _ = P ([g], weak) in n";
    let failure = check(
        &[("Store", source)],
        "let main () = let _ = Store::apply (func x -> x) in ()",
    )
    .unwrap_err();
    assert!(matches!(*failure, Failure::Unsupported(_)), "{failure:?}");
}

#[test]
fn visibility_applies_to_the_whole_recursive_group() {
    let library = [(
        "Parity",
        "pub type nat { Zero Succ nat }
        pub let rec even n = match n { case Zero -> true case Succ m -> odd m }
        and odd n = match n { case Zero -> false case Succ m -> even m }
        let rec hidden n = other n and other n = even n",
    )];
    check(
        &library,
        "let main () = let _ = Parity::even Parity::Zero in
        let _ = Parity::odd (Parity::Succ Parity::Zero) in ()",
    )
    .unwrap();
    for name in ["hidden", "other"] {
        let rejected = check(
            &library,
            &format!("let main () = let _ = Parity::{name} Parity::Zero in ()"),
        )
        .unwrap_err();
        assert!(
            matches!(*rejected, Failure::Unsupported(ref site) if site.span == (22..30 + name.len())),
            "{rejected:?}"
        );
    }
}

#[test]
fn nested_let_pattern_discovers_its_qualified_constructor() {
    check(
        &[("Data", "pub type item { Item i32 }")],
        "type wrapper<'a> { Wrap 'a }
         let unpack v = let Wrap Data::Item n = v in n + 1
         let main () = ()",
    )
    .unwrap();
}

const OPAQUE_LIBRARY: &str = "
    pub type opaque sealed { Sealed i32 }
    pub type opaque(eq) port { Port i32 }
    pub type opaque(eq) stack<'a, 'tag> { Stack rep<'a, 'tag> }
    type rep<'a, 'tag> { Empty More ('a, rep<'a, 'tag>) }
    pub let seal n = Sealed n
    pub let create n = Port n
    pub let read p = match p { case Port n -> n }
    pub let empty () = Stack Empty
    pub let push x s = match s { case Stack r -> Stack (More (x, r)) }
";

#[test]
fn opaque_equality_opt_in_derives_across_private_recursion_and_hides_representation() {
    let library = [("Net", OPAQUE_LIBRARY)];
    check(
        &library,
        "
        let main () =
          let p = Net::create 80 in
          let _ = p == Net::create 81 in
          let _ = {p: true} in
          let s = Net::push 1 (Net::empty ()) in
          let _ = s == s in
          let _ = {s: true} in ()
        ",
    )
    .unwrap();
    for expression in [
        "Net::seal 80 == Net::seal 81",
        "{Net::seal 80: true}",
        "Net::Port 80",
        "match Net::create 80 { case Net::Port n -> n }",
        "Net::Sealed 80",
        "match Net::seal 80 { case Net::Sealed n -> n }",
    ] {
        let program = format!("let main () = let _ = {expression} in ()");
        let failure = check(&library, &program).unwrap_err();
        assert!(
            matches!(*failure, Failure::Unresolved(_) | Failure::Unsupported(_)),
            "{expression}: {failure:?}"
        );
    }
}

#[test]
fn opaque_opt_in_key_and_equality_skip_phantom_but_not_stored_parameters() {
    let library = [("Net", OPAQUE_LIBRARY)];
    check(
        &library,
        "
        type good { Good Net::stack<i32, Net::sealed> }
        let main () =
          let g = Good (Net::push 1 (Net::empty ())) in
          let _ = g == g in
          let _ = {g: true} in ()
        ",
    )
    .unwrap();
    for body in [
        "let b = Bad (Net::push (Net::seal 1) (Net::empty ())) in let _ = b == b in ()",
        "let b = Bad (Net::push (Net::seal 1) (Net::empty ())) in let _ = {b: true} in ()",
    ] {
        let program =
            format!("type bad {{ Bad Net::stack<Net::sealed, i32> }} let main () = {body}");
        let failure = check(&library, &program).unwrap_err();
        assert!(matches!(*failure, Failure::Unsupported(_)), "{failure:?}");
    }
}

#[test]
fn opaque_opt_in_requirements_survive_imported_aliases() {
    let library = [
        ("Net", OPAQUE_LIBRARY),
        (
            "Eq",
            "pub let same x y = x == y
             pub let key k = {k: true}
             pub let store k v = {k: v}",
        ),
        (
            "Relay",
            "pub let same x y = Eq::same x y
             pub let key k = Eq::key k
             pub let store k v = Eq::store k v",
        ),
    ];
    check(
        &library,
        "
        type good { Good Net::stack<i32, Net::sealed> }
        let same = Relay::same
        let key = Relay::key
        let store = Relay::store
        let main () =
          let p = Net::create 1 in
          let _ = same p (Net::create 2) in
          let _ = key p in
          let _ = store p 1 in
          let g = Good (Net::push 1 (Net::empty ())) in
          let _ = same g g in
          let _ = key g in
          let _ = store g true in ()
        ",
    )
    .unwrap();
    for body in [
        "same (Net::seal 1) (Net::seal 2)",
        "key (Net::seal 1)",
        "store (Net::seal 1) true",
    ] {
        let program = format!(
            "let same = Relay::same let key = Relay::key let store = Relay::store
             let main () = let _ = {body} in ()"
        );
        let failure = check(&library, &program).unwrap_err();
        assert!(
            matches!(*failure, Failure::Unsupported(_)),
            "{body}: {failure:?}"
        );
    }
    let failure = check(
        &library,
        "
        let key = Relay::key
        type bad { Bad Net::stack<Net::sealed, i32> }
        let main () =
          let b = Bad (Net::push (Net::seal 1) (Net::empty ())) in
          let _ = key b in ()
        ",
    )
    .unwrap_err();
    assert!(matches!(*failure, Failure::Unsupported(_)), "{failure:?}");
}

#[test]
fn opaque_equality_opt_in_rejects_withheld_imported_representation() {
    let library = [
        ("Secret", "pub type opaque secret { Secret i32 }"),
        (
            "Bad",
            "pub type opaque(eq) leaked { Leaked Secret::secret }",
        ),
    ];
    let failure = check(&library, "type wrap { Wrap Bad::leaked } let main () = ()").unwrap_err();
    assert!(matches!(*failure, Failure::Unsupported(_)), "{failure:?}");
    let library = [
        (
            "Port",
            "pub type opaque(eq) port { Port i32 } pub let make n = Port n",
        ),
        (
            "Good",
            "pub type opaque(eq) wrapped { Wrapped Port::port }
             pub let wrap p = Wrapped p",
        ),
    ];
    check(
        &library,
        "
        let main () =
          let w = Good::wrap (Port::make 1) in
          let _ = w == Good::wrap (Port::make 2) in
          let _ = {w: true} in ()
        ",
    )
    .unwrap();
}
