//! Narrated build runner: one stage per proof, numbered, timed, and loud on
//! failure. `cargo run -p xtask -- all` is the whole pipeline.

mod stages;

use std::process::Command;
use std::time::Instant;

use stages::{find, STAGES};

fn main() {
    let requested: Vec<String> = std::env::args().skip(1).collect();
    let selected: Vec<usize> = if requested.is_empty() || requested.iter().any(|a| a == "all") {
        (0..STAGES.len()).collect()
    } else {
        let mut out = Vec::with_capacity(requested.len());
        for name in &requested {
            match find(name) {
                Some(index) => out.push(index),
                None => {
                    eprintln!("xtask: unknown stage `{name}`");
                    eprintln!("stages: {}", names());
                    std::process::exit(2);
                }
            }
        }
        out
    };

    for index in selected {
        let stage = &STAGES[index];
        println!(
            "[{}/{}] {} — {}",
            index + 1,
            STAGES.len(),
            stage.name,
            stage.why
        );
        let started = Instant::now();
        let output = Command::new(stage.program)
            .args(stage.args)
            .output()
            .unwrap_or_else(|error| {
                eprintln!("xtask: could not run `{}`: {error}", stage.program);
                std::process::exit(1);
            });
        let elapsed = started.elapsed().as_secs_f64();
        if output.status.success() {
            println!("      ok {elapsed:.2}s");
            continue;
        }

        let code = output
            .status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".into());
        eprintln!("      FAILED ({code}) in {elapsed:.2}s");
        eprintln!("      $ {} {}", stage.program, stage.args.join(" "));
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        let lines: Vec<&str> = combined.lines().collect();
        let start = lines.len().saturating_sub(40);
        eprintln!("      --- last {} line(s) ---", lines.len() - start);
        for line in &lines[start..] {
            eprintln!("      {line}");
        }
        std::process::exit(1);
    }
}

fn names() -> String {
    STAGES
        .iter()
        .map(|stage| stage.name)
        .collect::<Vec<_>>()
        .join(", ")
}
