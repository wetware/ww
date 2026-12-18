fn main() {
    println!("cargo:rerun-if-changed=fixture.capnp");
    println!("cargo:rerun-if-changed=../../../capnp/system.capnp");
    capnpc::CompilerCommand::new()
        .import_path("../../../capnp")
        .crate_provides("system", [0xbf5147b78c0e6a2f])
        .file("fixture.capnp")
        .run()
        .expect("compile policy Cell test schema");
}
