//! `sim_harn` — the harness binary. M0 only answers `--help`; M6 adds the
//! commands. Exit codes are part of the contract: 0 ok, 2 usage, 3 run failed,
//! 4 guard denied, 5 approval required.

use std::process::ExitCode;

const HELP: &str = "\
sim_harn — a verbose coding-agent harness

USAGE
  sim_harn --help
  sim_harn tool-serve --provider echo
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Some("tool-serve") => tool_serve(&args[1..]),
        Some("eval") => eval(&args[1..]),
        Some(other) => {
            eprintln!("sim_harn: unknown argument `{other}`\n");
            print!("{HELP}");
            ExitCode::from(2)
        }
    }
}

/// Run one split with the deterministic scripted suite and print the score.
fn eval(args: &[String]) -> ExitCode {
    let split = args
        .windows(2)
        .find(|pair| pair[0] == "--split")
        .map(|pair| pair[1].as_str())
        .unwrap_or("evolve");
    let split = match split {
        "evolve" => harness_eval::SplitName::Evolve,
        "heldout" | "heldOut" => harness_eval::SplitName::HeldOut,
        other => {
            eprintln!("sim_harn eval: unknown split `{other}` (evolve, heldOut)");
            return ExitCode::from(2);
        }
    };
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => {
            eprintln!("sim_harn eval: {error}");
            return ExitCode::from(3);
        }
    };
    match harness_eval::run_split(&root, split, &harness_eval::ScriptedCases) {
        Ok(report) => {
            println!(
                "{}/{}  score {:.2}",
                report.passed, report.total, report.score
            );
            if report.passed == report.total {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(3)
            }
        }
        Err(error) => {
            eprintln!("sim_harn eval: {error}");
            ExitCode::from(3)
        }
    }
}

/// Serve HMP on stdin/stdout. stdout is protocol only; this function never
/// prints there.
fn tool_serve(args: &[String]) -> ExitCode {
    let provider = args
        .windows(2)
        .find(|pair| pair[0] == "--provider")
        .map(|pair| pair[1].as_str())
        .unwrap_or("echo");
    match provider {
        "echo" => {
            let mut provider = harness_protocol::echo::EchoProvider;
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            match harness_protocol::serve(&mut provider, stdin.lock(), stdout.lock()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("sim_harn tool-serve: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        other => {
            eprintln!("sim_harn tool-serve: unknown provider `{other}` (echo)");
            ExitCode::from(2)
        }
    }
}
