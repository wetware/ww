//! Generate identical command bytes before either the native or guest meter starts.
use std::fmt::Write;

type Case = (String, String, [u8; 2], [&'static str; 2]);

pub fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    // V/W select guarded planning. M/N select full discovery. In each pair
    // the first mode is the conservative construction reference.
    for n in [8, 64, 128, 255, 256, 512] {
        let mut chain = String::from("let f0 x = x\n");
        for i in 1..=n {
            writeln!(chain, "let f{i} x = f{} x", i - 1).unwrap();
        }
        let mut add = |name: &str, tail: &str, expected| {
            cases.push((
                format!("{name}{n}"),
                format!("{chain}{tail}"),
                *b"VW",
                expected,
            ));
        };
        let limit = |last| if n > last { "RowLimit" } else { "ok" };
        add("plain", "let main () = ()", ["ok"; 2]);
        add("isolated", "let main () !pure = ()", [limit(255), "ok"]);
        add(
            "connected",
            &format!("let main () !pure = f{n} ()"),
            [limit(254), "ok"],
        );
        if matches!(n, 128 | 512) {
            add(
                "alias",
                &format!("let a = f{n} let main () !pure = a ()"),
                [limit(254); 2],
            );
            add(
                "capture",
                &format!("let outer k = let inner () !pure = k () in f{n} (k ()) let main () = ()"),
                [limit(254); 2],
            );
            add(
                "higher",
                &format!("let apply f x = f x let main () !pure = apply f{n} ()"),
                [limit(254); 2],
            );
        }
        if n == 256 {
            cases.push((
                "full256".into(),
                format!("{chain}let main () !pure = ()"),
                *b"MN",
                ["WorkLimit", "ok"],
            ));
        }
    }
    for n in [128, 256, 512] {
        let mut library = String::new();
        for i in 0..n {
            writeln!(library, "let id{i} x = x\nlet use{i} x !pure = id{i} x").unwrap();
        }
        library.push_str("let main () = ()");
        cases.push((
            format!("library{n}"),
            library,
            *b"VW",
            [if n == 512 { "WorkLimit" } else { "ok" }; 2],
        ));
    }
    cases
}
