mod interfaces_build;

fn main() {
    println!("cargo:rerun-if-changed=interfaces_build.rs");
    if std::env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "wasm32" {
        interfaces_build::compile(".", "system");
    }
    println!("cargo:rerun-if-changed=topic.capnp");
    println!("cargo:rerun-if-changed=relay.capnp");
    println!("cargo:rerun-if-changed=pressure.capnp");
    println!("cargo:rerun-if-changed=lifecycle.capnp");
    capnpc::CompilerCommand::new()
        .file("topic.capnp")
        .file("relay.capnp")
        .file("pressure.capnp")
        .file("lifecycle.capnp")
        .run()
        .expect("compile experimental Topic schema");
}
