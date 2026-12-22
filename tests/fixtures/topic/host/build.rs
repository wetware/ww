#[path = "../interfaces_build.rs"]
mod interfaces_build;

fn main() {
    println!("cargo:rerun-if-changed=../interfaces_build.rs");
    interfaces_build::compile("..", "authority");
}
