fn main() {
    println!("cargo:rerun-if-env-changed=WW_GLIA_COMPLETION_EXPERIMENTAL");
    println!("cargo:rustc-check-cfg=cfg(completion_experimental)");
    if std::env::var("WW_GLIA_COMPLETION_EXPERIMENTAL").is_ok_and(|v| v == "1") {
        println!("cargo:rustc-cfg=completion_experimental");
    }
}
