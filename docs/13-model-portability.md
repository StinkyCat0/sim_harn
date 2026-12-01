# Model portability

What happens when the operator changes the provider or model, and therefore the
context window. This documents the audit performed on 2026-12-01 and the fixes
shipped with it.

## The problem the audit found

Three P1 defects made a model switch unsafe:

1. `eval --policy model`, the `improve` baseline, and every candidate ran
   through `run_case_with_harness`, which used the bundle's 1,048,576-token
   ceiling and never called `ProviderConfig::fit_window`. A 4k model could be
   asked to accept a 128k prompt; the provider error became a terminal stop and
   every case scored zero.
2. `ModelProposer::build_prompt` concatenated the contract, every editable file,
   the full SIM, feedback, and history with no bound. A small-window model
   overflowed before its first round, and the repair turn made the prompt larger.
3. Tool descriptor schemas (~1.1k tokens for the default bundle) were outside
   every fitted budget, so even `chat`/`run` could exceed a small window once
   history was non-trivial.

## What the harness does now

`ProviderConfig::fit(ceiling, tool_tokens)` computes one contract for every
model-backed path (`chat`, `run`, `eval --policy model`, `improve`
baseline/candidates, proposer):

```text
window = min(bundle_ceiling, model.context_window)
reply  = maxTokens, capped at window / 2
prompt = window - reply - serialized_tool_schema_tokens
if prompt < 256: reply = min(reply, window / 4); recompute prompt
```

- Requests send the fitted `reply` as their `max_tokens`, so the reserved and
  requested ceilings agree.
- `max_tool_tokens` derives from `prompt / 8` (512 floor), not a fixed 2,000.
- `tool_tokens` is the serialized descriptor JSON length / 4, computed once per
  profile.
- Model eval cases carry a `CaseBudget { prompt, reply }` and the real
  `PolicyRef` label; scripted cases keep the bundle's scripted label.

The proposer is bounded separately: it estimates prompt tokens from bytes,
then trims history, then failure details, then old SIM attempts (last four per
problem, strings capped) until prompt plus reply fits. If even the trimmed
prompt cannot fit, it returns an error naming the estimate and budget instead
of sending. The repair turn reuses the same bounded prompt and applies the same
limit.

## What the SIM does when the model changes

- Every attempt already records `provenance { runId, domain, benchmark,
  policy{provider,model}, harnessDigest, round }`. The proposer now also receives
  the **current** `policy` and `benchmark` and prints them above the SIM with a
  note that other models' entries are prior evidence, not this model's result.
  This makes paper rules 2, 4, and 8 decidable instead of advisory.
- The keep gate is computed against the current run's freshly measured baseline,
  so a candidate never inherits another model's score.
- A continued run keeps its target domain and its `parent_run_id`; each new
  attempt records the current policy provenance.
- Ledger writes are validated against `sim-record.schema.json` before the
  atomic rename, so an over-limit append cannot replace a valid ledger.

## Honest limits

- Round history is still rebuilt from the current process only: a resumed run
  passes an empty `history` to the proposer even though the ledger has earlier
  attempts. The SIM attempts still carry the evidence; the round summaries do
  not.
- `improve` re-runs the full baseline on every invocation. A same-model resume
  with the same harness digest could reuse the last accepted attempt's
  `passed/total`; a changed model correctly cannot.
- The proposer can see other models' provenance and is told the current setting,
  but no code filters or downweights those entries numerically. The rationales
  are advisory input, not gated evidence.
- Evidence remains single-host/single-model until a second preset is measured on
  the same cases.

## Verification

- `cargo test --workspace` 247 passed, 0 failed after these changes.
- `cargo clippy --workspace --all-targets -- -D warnings` clean.
- Provider tests cover large-window, tool-schema, and tiny-window fitting; SIM
  tests cover proposer trimming, impossible budgets, and pre-write validation;
  the eval path is exercised by the workspace suite.
