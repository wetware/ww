fn main() {
    println!("cargo:rerun-if-changed=result.capnp");
    capnpc::CompilerCommand::new()
        .file("result.capnp")
        .run()
        .expect("compile ResultSink schema");
}
