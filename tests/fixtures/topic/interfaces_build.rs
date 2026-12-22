// Compile the same experimental contract against each side's existing types.
pub fn compile(dir: &str, bindings: &str) {
    for schema in ["topic", "discovery"] {
        println!("cargo:rerun-if-changed={dir}/../../../capnp/{schema}.capnp");
    }
    println!("cargo:rerun-if-changed={dir}/interfaces.capnp");
    capnpc::CompilerCommand::new()
        .src_prefix(dir)
        .import_path(format!("{dir}/../../../capnp"))
        .crate_provides(bindings, [0x9afc2c7ae7252385, 0xacab3f1064b59511])
        .file(format!("{dir}/interfaces.capnp"))
        .run()
        .expect("compile experimental Interfaces schema");
}
