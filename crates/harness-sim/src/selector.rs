//! Selection weighs measured gain against edit size and regressions. The rule
//! is deliberately boring and deterministic.

use harness_provider::ProviderConfig;

#[derive(Clone, Debug, PartialEq)]
pub struct CandidateScore {
    pub index: usize,
    pub score: f64,
    pub files_changed: u32,
    pub regressions: u32,
}

pub struct SelectContext {
    pub candidates: Vec<CandidateScore>,
    pub baseline: f64,
}

pub trait Selector {
    fn select(&self, context: &SelectContext) -> Option<usize>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RuleSelector;

impl RuleSelector {
    pub fn utility(candidate: &CandidateScore, baseline: f64) -> f64 {
        (candidate.score - baseline)
            - 0.5 * f64::from(candidate.files_changed)
            - 2.0 * f64::from(candidate.regressions)
    }
}

impl Selector for RuleSelector {
    fn select(&self, context: &SelectContext) -> Option<usize> {
        let mut best: Option<(usize, f64)> = None;
        for candidate in &context.candidates {
            let utility = Self::utility(candidate, context.baseline);
            if best.map(|(_, value)| utility > value).unwrap_or(true) {
                best = Some((candidate.index, utility));
            }
        }
        best.map(|(index, _)| index)
    }
}

/// Model-backed selector. It reads the same metrics and returns an index; an
/// unparseable answer falls back to the rule, because a stuck selector should
/// not stall a round.
pub struct ModelSelector {
    pub config: ProviderConfig,
}

impl Selector for ModelSelector {
    fn select(&self, context: &SelectContext) -> Option<usize> {
        let mut prompt = String::from(
            "You are the harness selector. Choose the candidate that best improves the score \
             without regressions or unnecessary edits. Reply with exactly one integer index.\n\n",
        );
        prompt.push_str(&format!("baseline score: {:.2}\n", context.baseline));
        for candidate in &context.candidates {
            prompt.push_str(&format!(
                "index {}: score {:.2}, files changed {}, regressions {}\n",
                candidate.index, candidate.score, candidate.files_changed, candidate.regressions
            ));
        }
        match harness_provider::complete(&self.config, &prompt, &[]) {
            Ok(reply) => {
                let index = reply
                    .text
                    .split(|c: char| !c.is_ascii_digit())
                    .filter(|part| !part.is_empty())
                    .filter_map(|part| part.parse::<usize>().ok())
                    .find(|index| context.candidates.iter().any(|c| c.index == *index));
                index.or_else(|| RuleSelector.select(context))
            }
            Err(_) => RuleSelector.select(context),
        }
    }
}
