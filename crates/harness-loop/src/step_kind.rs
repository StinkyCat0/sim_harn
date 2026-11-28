//! Step kinds are the vocabulary of a run report. Strings (not an enum) are
//! used in `StepRecord` so evals can assert on them without a shared enum.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Assistant,
    Finish,
    Tool,
    Guard,
    Verify,
    SubRun,
}

impl StepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StepKind::Assistant => "assistant",
            StepKind::Finish => "finish",
            StepKind::Tool => "tool",
            StepKind::Guard => "guard",
            StepKind::Verify => "verify",
            StepKind::SubRun => "delegate",
        }
    }
}
