fn main() {
    println!("cargo:rerun-if-changed=topic.capnp");
    capnpc::CompilerCommand::new()
        .file("topic.capnp")
        .run()
        .expect("compile experimental Topic schema");
}
