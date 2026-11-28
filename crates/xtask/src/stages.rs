//! The stage table. Each stage is one command with a stated purpose: the
//! output of `xtask` is the claim, the command is the evidence.

#[derive(Clone, Copy, Debug)]
pub struct Stage {
    pub name: &'static str,
    /// What a green run of this stage proves. Printed with the stage banner.
    pub why: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
}

pub const STAGES: &[Stage] = &[
    Stage {
        name: "fmt",
        why: "formatting is canonical so diffs are reviewable",
        program: "cargo",
        args: &["fmt", "--all", "--", "--check"],
    },
    Stage {
        name: "check",
        why: "every crate type-checks",
        program: "cargo",
        args: &["check", "--workspace", "--all-targets"],
    },
    Stage {
        name: "schema",
        why: "every schema and fixture agrees",
        program: "cargo",
        args: &["test", "-p", "harness-schema", "--test", "conformance"],
    },
    Stage {
        name: "protocol",
        why: "the wire protocol holds its contracts",
        program: "cargo",
        args: &["test", "-p", "harness-protocol"],
    },
    Stage {
        name: "units",
        why: "layer invariants",
        program: "cargo",
        args: &["test", "--workspace", "--lib"],
    },
    Stage {
        name: "e2e",
        why: "the layers compose",
        program: "cargo",
        args: &["test", "-p", "harness-cli", "--test", "end_to_end"],
    },
    Stage {
        name: "build",
        why: "the shipped binary links",
        program: "cargo",
        args: &["build", "--release", "-p", "harness-cli"],
    },
];

/// Index and stage for a name, for `xtask <stage>` and error messages.
pub fn find(name: &str) -> Option<usize> {
    STAGES.iter().position(|stage| stage.name == name)
}
