fn main() {
    if std::env::var("TARGET").unwrap() == "wasm32-wasip3" {
        // Limit this qualification guest's memory without changing Host policy.
        println!("cargo:rustc-link-arg=--max-memory=134217728");
    }
}
