mod forwarder;
mod ipc;
mod protocol;

use std::io;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

fn main() -> ExitCode {
    let endpoints = match ipc::resolve_endpoints() {
        Ok(endpoints) => endpoints,
        Err(err) => {
            eprintln!("switchinput-host: failed to resolve IPC endpoint: {err}");
            return ExitCode::FAILURE;
        }
    };

    let inbox = Arc::new(forwarder::SharedInbox::new());
    let reader_inbox = Arc::clone(&inbox);
    let reader_handle = thread::spawn(move || {
        let stdin = io::stdin();
        forwarder::run_stdin_reader(stdin.lock(), &reader_inbox)
    });

    let stdout = io::stdout();
    forwarder::run_forwarder(&inbox, env!("CARGO_PKG_VERSION"), stdout.lock(), || {
        ipc::connect_any(&endpoints)
    });

    match reader_handle.join() {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            eprintln!("switchinput-host: invalid stdin frame: {err}");
        }
        Err(_) => {
            eprintln!("switchinput-host: stdin reader thread panicked");
        }
    }

    ExitCode::SUCCESS
}
