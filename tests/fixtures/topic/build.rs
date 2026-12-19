fn main() {
    println!("cargo:rerun-if-changed=topic.capnp");
    println!("cargo:rerun-if-changed=relay.capnp");
    capnpc::CompilerCommand::new()
        .file("topic.capnp")
        .file("relay.capnp")
        .run()
        .expect("compile experimental Topic schema");
}
