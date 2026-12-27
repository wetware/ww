#[path = "../proof/dictionary_demo.rs"]
mod dictionary_demo;

use dictionary_demo::{render_process_result, run_dictionary_demo};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let output = render_process_result(run_dictionary_demo().await);
    print!("{}", output.stdout);
    eprint!("{}", output.stderr);
    if output.exit_code != 0 {
        std::process::exit(output.exit_code);
    }
}
