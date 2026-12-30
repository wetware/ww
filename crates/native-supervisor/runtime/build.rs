fn main() {
    // libseccomp-sys emits -lseccomp after rustc's static libc. Resolve the
    // archive's stack protector symbols with a final pass over musl.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl") {
        println!("cargo:rustc-link-arg-bin=ww-native-supervisor=-lc");
    }
    let mut compiler = capnpc::CompilerCommand::new();
    compiler.src_prefix("../../../capnp");
    for schema in ["native", "system", "auth", "routing", "http"] {
        let path = format!("../../../capnp/{schema}.capnp");
        println!("cargo:rerun-if-changed={path}");
        compiler.file(path);
    }
    compiler
        .run()
        .expect("compile private NativeExecutor wire bindings");
}
