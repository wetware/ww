fn main() {
    println!("cargo:rerun-if-changed=topic.capnp");
    println!("cargo:rerun-if-changed=relay.capnp");
    println!("cargo:rerun-if-changed=pressure.capnp");
    println!("cargo:rerun-if-changed=lifecycle.capnp");
    println!("cargo:rerun-if-changed=survey.capnp");
    println!("cargo:rerun-if-changed=survey_fixture.capnp");
    println!("cargo:rerun-if-changed=survey_gradual.capnp");
    println!("cargo:rerun-if-changed=survey_v1_fixture.capnp");
    capnpc::CompilerCommand::new()
        .file("topic.capnp")
        .file("relay.capnp")
        .file("pressure.capnp")
        .file("lifecycle.capnp")
        .file("survey.capnp")
        .file("survey_fixture.capnp")
        .file("survey_gradual.capnp")
        .file("survey_v1_fixture.capnp")
        .run()
        .expect("compile experimental Topic schema");
}
