use std::io;
use std::process::ExitCode;

use server::auth::resolve_data_dir;
use server::pairing::run_native_host_stdio;

fn main() -> ExitCode {
    let caller_origin = std::env::args().nth(1);
    let data_dir = resolve_data_dir();

    let stdin = io::stdin();
    let stdout = io::stdout();

    match run_native_host_stdio(
        &data_dir,
        caller_origin.as_deref(),
        stdin.lock(),
        stdout.lock(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("tool53-native-host error: {err}");
            ExitCode::FAILURE
        }
    }
}
