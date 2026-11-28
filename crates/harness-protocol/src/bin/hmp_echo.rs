//! Minimal HMP server binary for the protocol tests. stdout is protocol only;
//! diagnostics belong on stderr.

use std::io;

use harness_protocol::echo::EchoProvider;
use harness_protocol::serve;

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut provider = EchoProvider;
    serve(&mut provider, stdin.lock(), stdout.lock()).map_err(io::Error::other)
}
