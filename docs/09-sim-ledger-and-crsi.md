# SIM ledger and CRSI

Self-Improvement Memory is the optimizer's memory, not the task agent's. It
groups selected harness edits by the recurring problem they address and keeps
the rationale, the predicted and observed outcomes, and the evaluation context
for every attempt. A continuation run receives the source harness and the
source ledger, and keeps appending to the same problem entries.

The paper's two schemas live in `schema/v1/harness/sim-record.schema.json` and
`schema/v1/harness/edit-manifest.schema.json`. The Rust mirror is
`harness_schema::{SimRecord, EditManifest}`; the ledger I/O is
`harness-sim::record_io`, which validates before writing and fsyncs both the
temporary file and the containing directory.

## Shape

```text
sim.json
  v, nextId, carriedFrom?{arm, domain, into}
  aliases: { problemId -> problemId }
  problems: [
    { id, name, openedRound, attempts: [ attempt ] }
  ]
attempt = { attemptId, round, sample, accepted, backfilled, what, files,
            predicted, fixed, missed, passed, total, domain, provenance }
```

`provenance` is `{runId, domain, benchmark, policy{provider,model},
harnessDigest, round}` and is what makes a source attempt interpretable after a
benchmark or model change.

## Merge policy

Name matching is trimmed, not exact: `" premature completion "` is the same
problem as `"premature completion"`.

1. A name that trims to an existing problem's name appends to that problem.
2. A *newly minted id* whose name matches an existing problem does not create
   a duplicate: the minted id becomes an alias of the existing one
   (`aliases["P7"] = "P1"`), the attempt appends to `P1`, and `nextId` moves
   past the minted id. No `P7` problem exists.
3. A genuinely new name mints `P<nextId>`, creates the problem with
   `openedRound` equal to the attempt's round, and bumps `nextId`.
4. An explicit id that is already a problem appends to it. Explicit ids are
   only for deliberate reuse; the normal path mints.

`accepted` means the selector chose the edit, even if every prediction missed.
`fixed = predicted ∩ passed`, `missed = predicted \ passed`, both computed after
evaluation and stored on the attempt.

### Inferred fields

The paper does not define two fields, so they are pinned here:

- **`sample`** — the candidate index within the round (`0..k-1`). It is the
  position in the proposer's candidate list, so `sample` plus `round` names one
  evaluated candidate.
- **`backfilled`** — true only when an attempt was carried from a source run
  and re-evaluated on the target without being re-proposed. A normal target
  round proposes a new candidate, so it records `false`; the continuation
  fixture carries a `true` attempt to keep the schema exercised. If a later
  paper revision defines these differently, change `prediction_check.rs` and
  this section together.

## Round order

```mermaid
flowchart LR
  A[load sim] --> B[propose k candidates]
  B --> C[apply each to<br/>rounds/n/candidates/i/harness]
  C --> D[write + fsync<br/>edit-manifest.json]
  D --> E[evaluate on evolve split]
  E --> F[select at most one<br/>keep gate: utility > 0,<br/>no regressions]
  F -->|kept| G[append one attempt<br/>save sim atomically]
  F -->|none or gated out| H[sim unchanged]
  G --> I[rounds/n/outcome.json]
  H --> I
```

Two invariants are structural, not conventional:

- A manifest exists and is durable **before** the evaluation that can score it.
  A score without a prior manifest is not evidence.
- Only the kept candidate is recorded. Rejected candidates — including a
  selector's pick that fails the keep gate — keep their manifests and eval
  reports under `rounds/<n>/`, but never enter SIM.

`EvalSuiteEvaluator` uses the deterministic scripted evolve suite. It proves
the ordering, selection, and ledger mechanics; it does not read the candidate
harness, so it cannot show that a prompt edit improved a model. `ModelProposer`
and `ModelSelector` are the model-backed path and require a configured provider.

## Continuation

`continue_run(source, sourceRun, sourceDomain, targetRun, targetDomain)` copies
`problems`, `aliases`, and `nextId` unchanged and sets:

```json
"carriedFrom": { "arm": "<source run>", "domain": "<source domain>", "into": "<target run>" }
```

Source attempts are never rewritten. New target attempts carry the target
`runId` and `domain` in `provenance`, so the same problem can hold attempts from
several arms and the record still says which arm produced each one.

## Proposer and selector

The proposer receives the full SIM, the latest feedback, and earlier round
summaries — never the held-out split. `prompts/proposer.md` embeds the paper's
Appendix D.2 rules 1–8 verbatim and then states the JSON output contract.

`RuleSelector` maximizes `score − baseline − 0.5·filesChanged −
2.0·regressions`; ties keep the earliest candidate. `ModelSelector` asks the
model for an index and falls back to the rule.

Either selector's pick then passes a keep gate in `run_round`: it is kept only
if its rule utility is strictly positive (it beats the baseline after the edit
cost) and it has zero regressions (no case in the feedback's `passed` list now
fails). A pick that fails the gate is treated as no selection: `outcome.json`
records `selected: null` and `simChanged: false`, no attempt is appended, and
the base harness for the next round stays unchanged.
