use glia_frontend::analysis::{ExportKind, Failure};
use glia_frontend::lookup::{CheckedModuleExports, ModuleLookupError, VisibleExport};
use glia_frontend::source::{FhsLibrary, ParseOrigin, ResolveError};

fn library(files: &[(&str, &str)]) -> (tempfile::TempDir, FhsLibrary) {
    let directory = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(directory.path().join(name), text).unwrap();
    }
    let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
    (directory, library)
}

#[test]
fn module_names_lists_sorted_validated_regular_files_only() {
    let directory = tempfile::tempdir().unwrap();
    for name in [
        "Zeta.glia",
        "Alpha.glia",
        "Broken.glia",
        "README.txt",
        "Bad-Name.glia",
    ] {
        std::fs::write(directory.path().join(name), "let value = ").unwrap();
    }
    std::fs::create_dir(directory.path().join("Folder.glia")).unwrap();
    let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
    assert_eq!(library.module_names().unwrap(), ["Alpha", "Broken", "Zeta"]);
}

#[test]
fn module_names_and_exports_keep_late_positions_eligible() {
    let directory = tempfile::tempdir().unwrap();
    let mut source = String::new();
    for index in 0..128 {
        std::fs::write(directory.path().join(format!("Alpha{index}.glia")), "").unwrap();
        source.push_str(&format!("pub let item{index} = 1\n"));
    }
    source.push_str("pub let tail = 3\n");
    std::fs::write(directory.path().join("Zeta.glia"), source).unwrap();
    let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
    let names = library.module_names().unwrap();
    assert_eq!(names.len(), 129);
    assert_eq!(names[128], "Zeta");
    let mut work = 1 << 24;
    let exports = library.module_exports("Zeta", &mut work).unwrap();
    assert_eq!(exports.exports[128].name, "tail");
}

#[test]
fn oversized_dependency_stops_lookup_as_incomplete() {
    let source = " ".repeat(64 * 1024 + 1);
    let (_directory, library) =
        library(&[("Entry.glia", "let x = Huge::x\n"), ("Huge.glia", &source)]);
    let error = library.module_exports("Entry", &mut 100_000).unwrap_err();
    assert!(error.is_incomplete(), "{error}");
    assert!(matches!(
        error,
        ModuleLookupError::Resolve(ResolveError::Source(_))
    ));
}

#[test]
fn module_exports_reports_checked_public_exports_and_links_dependencies() {
    let (_directory, library) = library(&[
        (
            "Alpha.glia",
            "let helper = 0\npub let value = 1\n\
             pub let from_beta = Beta::number\npub let identity x = x\npub let alias = value\n",
        ),
        ("Beta.glia", "pub let number = 7\n"),
    ]);
    let mut work = 1 << 20;
    let exports = library.module_exports("Alpha", &mut work).unwrap();
    assert_eq!(
        exports,
        CheckedModuleExports {
            module: "Alpha".to_owned(),
            exports: vec![
                VisibleExport {
                    name: "value".to_owned(),
                    kind: ExportKind::Value,
                    arity: 0,
                },
                VisibleExport {
                    name: "from_beta".to_owned(),
                    kind: ExportKind::Alias,
                    arity: 0,
                },
                VisibleExport {
                    name: "identity".to_owned(),
                    kind: ExportKind::Function,
                    arity: 1,
                },
                VisibleExport {
                    name: "alias".to_owned(),
                    kind: ExportKind::Alias,
                    arity: 0,
                },
            ],
        }
    );
}

#[test]
fn module_exports_keeps_late_exports_and_reports_incomplete_checks() {
    let (_directory, library) = library(&[(
        "Alpha.glia",
        "pub let first = 1\npub let second x = x\npub let third = 3\n",
    )]);
    let mut work = 1 << 20;
    let complete = library.module_exports("Alpha", &mut work).unwrap();
    assert_eq!(
        complete.exports,
        vec![
            VisibleExport {
                name: "first".to_owned(),
                kind: ExportKind::Value,
                arity: 0,
            },
            VisibleExport {
                name: "second".to_owned(),
                kind: ExportKind::Function,
                arity: 1,
            },
            VisibleExport {
                name: "third".to_owned(),
                kind: ExportKind::Value,
                arity: 0,
            },
        ]
    );

    let mut no_work = 0;
    let error = library.module_exports("Alpha", &mut no_work).unwrap_err();
    assert!(error.is_incomplete(), "{error}");
    let ModuleLookupError::Check(error) = error else {
        panic!("expected checker resource failure");
    };
    assert!(matches!(
        error.failure,
        Failure::Resource(glia_frontend::types::Error::WorkLimit)
    ));
}

#[test]
fn module_exports_checks_operations_without_evaluating_initializers() {
    let (_directory, library) = library(&[
        (
            "Output.glia",
            "pub let greeting = perform IO::write_string \"not evaluated\"\npub let emit x = perform IO::write_string x\n",
        ),
    ]);
    let mut work = 1 << 20;
    let exports = library.module_exports("Output", &mut work).unwrap();
    assert_eq!(
        exports.exports,
        vec![
            VisibleExport {
                name: "greeting".to_owned(),
                kind: ExportKind::Value,
                arity: 0,
            },
            VisibleExport {
                name: "emit".to_owned(),
                kind: ExportKind::Function,
                arity: 1,
            },
        ]
    );
}

#[test]
fn module_exports_preserves_parse_check_and_resolution_diagnostics() {
    let (_directory, library) = library(&[
        ("Broken.glia", "let value = "),
        ("Bad.glia", "let value = missing\n"),
        ("Consumer.glia", "let value = Impure::value\n"),
        (
            "Impure.glia",
            "pub let value = perform IO::write_string \"x\"\n",
        ),
    ]);
    let mut work = 1 << 20;

    let error = library.module_exports("Broken", &mut work).unwrap_err();
    let ModuleLookupError::Resolve(ResolveError::Parse { origin, diagnostic }) = error else {
        panic!("expected resolver parse diagnostic");
    };
    assert!(matches!(
        origin,
        ParseOrigin::Module { ref name, ref path } if name.as_ref() == "Broken"
            && path.as_ref() == "lib/glia/stdlib/Broken.glia"
    ));
    assert_eq!(diagnostic.span, 12..12);

    let error = library.module_exports("Bad", &mut work).unwrap_err();
    let ModuleLookupError::Check(error) = error else {
        panic!("expected module check diagnostic");
    };
    let Failure::Unresolved(origin) = error.failure else {
        panic!("expected unresolved diagnostic");
    };
    assert_eq!(
        error
            .sources
            .get(origin.source)
            .and_then(|source| source.path),
        Some("lib/glia/stdlib/Bad.glia")
    );
    assert_eq!(error.sources.resolve(&origin), Some("missing"));

    let error = library.module_exports("Missing", &mut work).unwrap_err();
    assert!(matches!(
        error,
        ModuleLookupError::Resolve(ResolveError::MissingModule(ref name)) if name == "Missing"
    ));

    let error = library.module_exports("Consumer", &mut work).unwrap_err();
    let ModuleLookupError::Check(error) = error else {
        panic!("expected module check diagnostic");
    };
    let Failure::Unsupported(origin) = error.failure else {
        panic!("expected impure imported initializer rejection");
    };
    assert_eq!(
        error
            .sources
            .get(origin.source)
            .and_then(|source| source.path),
        Some("lib/glia/stdlib/Impure.glia")
    );
}

#[test]
fn module_exports_rejects_an_escaping_private_type() {
    let (_directory, library) = library(&[(
        "Private.glia",
        "type secret { Secret } pub let expose = Secret",
    )]);
    let Err(ModuleLookupError::Check(error)) = library.module_exports("Private", &mut (1 << 20))
    else {
        panic!("expected invalid public interface");
    };
    let Failure::Unsupported(origin) = error.failure else {
        panic!("expected a private type escape");
    };
    assert_eq!(error.sources.resolve(&origin), Some("expose"));
}

#[test]
fn module_exports_include_public_types_and_public_constructors_only() {
    let (_directory, library) = library(&[(
        "Data.glia",
        "type hidden { Hidden }\n\
         pub type opaque port { Port i32 }\n\
         pub type choice { First Second i32 }\n\
         pub let value = 1\n",
    )]);
    let mut work = 1 << 20;
    let exports = library.module_exports("Data", &mut work).unwrap();
    assert_eq!(
        exports.exports,
        vec![
            VisibleExport {
                name: "port".to_owned(),
                kind: ExportKind::Type,
                arity: 0,
            },
            VisibleExport {
                name: "choice".to_owned(),
                kind: ExportKind::Type,
                arity: 0,
            },
            VisibleExport {
                name: "First".to_owned(),
                kind: ExportKind::Constructor,
                arity: 0,
            },
            VisibleExport {
                name: "Second".to_owned(),
                kind: ExportKind::Constructor,
                arity: 0,
            },
            VisibleExport {
                name: "value".to_owned(),
                kind: ExportKind::Value,
                arity: 0,
            },
        ]
    );
}

#[test]
fn provider_read_failure_is_incomplete() {
    let (directory, library) = library(&[]);
    std::fs::write(directory.path().join("Binary.glia"), [0xff, 0xfe]).unwrap();
    let error = library
        .module_exports("Binary", &mut (1 << 20))
        .unwrap_err();
    assert!(matches!(
        error,
        ModuleLookupError::Resolve(ResolveError::Provider(_))
    ));
    assert!(error.is_incomplete(), "{error}");
}
