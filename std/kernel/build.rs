fn main() {
    println!("cargo:rerun-if-changed=../../src/kernel/registration.capnp");
    println!("cargo:rerun-if-changed=../../capnp/system.capnp");
    capnpc::CompilerCommand::new()
        .src_prefix("../../src/kernel")
        .import_path("../../capnp")
        .crate_provides("system", [0xbf5147b78c0e6a2f])
        .file("../../src/kernel/registration.capnp")
        .run()
        .expect("compile private PID0 registration schema");
}
