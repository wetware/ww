pub fn doubling(depth: usize) -> String {
    use std::fmt::Write;
    let mut source = String::from("let f0 x = x\n");
    for i in 1..=depth {
        writeln!(source, "let f{i} x = f{0} (f{0} x)", i - 1).unwrap();
    }
    writeln!(source, "let main () = let _ = f{depth} 7 in ()").unwrap();
    source
}
