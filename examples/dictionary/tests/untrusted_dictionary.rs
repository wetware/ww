#[path = "../proof/dictionary_demo.rs"]
mod dictionary_demo;

use dictionary::{BASEBALL_DEFINITION, PRESENTATION_DEFINITION};
use dictionary_demo::{
    render_process_result, run_dictionary_demo, EXPECTED_CLIENT_STDOUT, EXPECTED_OWNER_STDOUT,
    EXPECTED_TRANSCRIPT,
};

#[tokio::test(flavor = "current_thread")]
async fn untrusted_dictionary_demonstrates_all_four_outcomes() {
    let evidence = run_dictionary_demo()
        .await
        .expect("dictionary demonstration failed");

    // 1. The client looks up pitch and obtains the expected definition.
    assert_eq!(evidence.client_stdout, EXPECTED_CLIENT_STDOUT);
    assert!(evidence
        .client_stdout
        .contains("lookup(\"pitch\") -> Entry"));
    assert!(evidence
        .client_stdout
        .contains(&format!("Entry.read() -> {BASEBALL_DEFINITION}")));

    // 2. The runtime capability boundary refuses the client's update.
    assert!(evidence
        .client_stdout
        .contains("Entry.update(...) -> DENIED permissionDenied (Entry.update)"));
    assert_eq!(
        evidence.updates_before_owner, 0,
        "refused update reached the dictionary server"
    );

    // 3. The owner independently reads back the unchanged entry.
    assert_eq!(evidence.owner_stdout, EXPECTED_OWNER_STDOUT);
    assert!(evidence
        .owner_stdout
        .contains(&format!("  Entry.read() -> {BASEBALL_DEFINITION}")));

    // 4. The owner updates the same entry using retained authority.
    assert!(evidence
        .owner_stdout
        .contains("Entry.update(...) -> ALLOWED"));
    assert!(evidence
        .owner_stdout
        .contains(&format!("    - {PRESENTATION_DEFINITION}")));
    assert_eq!(evidence.updates_after_owner, 1);
    assert_eq!(
        evidence.final_definitions,
        vec![
            BASEBALL_DEFINITION.to_owned(),
            PRESENTATION_DEFINITION.to_owned()
        ]
    );

    assert_eq!(evidence.transcript, EXPECTED_TRANSCRIPT);
    let output = render_process_result(Ok(evidence));
    assert_eq!(output.exit_code, 0);
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, EXPECTED_TRANSCRIPT);
}
