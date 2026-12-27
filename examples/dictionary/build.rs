fn main() {
    println!("cargo:rerun-if-changed=dictionary.capnp");
    capnpc::CompilerCommand::new()
        .file("dictionary.capnp")
        .run()
        .expect("failed to compile dictionary.capnp");
}
