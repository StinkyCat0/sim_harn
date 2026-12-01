# SIM production readiness

Audit date 2026-12-01. Scope: the harness-editing loop (`sim_harn improve`,
`sim_harn sim`) and the chat ledger sharing its record shape. Line numbers are
from the audited snapshot; measured numbers come only from `sim-lab/README.md`.

## 1. What exists and is load-bearing

| Piece | Where | What it guarantees |
|---|---|---|
| Ledger schema + validation | `schema/v1/harness/sim-record.schema.json`, `harness_schema::SimRecord`, `record_io::decode` (`crates/harness-sim/src/record_io.rs:54-75`) | Parse and schema errors name file and pointer. |
| Durable atomic write | `record_io.rs:79-108` | Temp fsync, rename, directory fsync; no half-written ledger. |
| Merge and aliases | `merge_policy::append_attempt` (`merge_policy.rs:51`), `docs/09` | Trimmed-name match, minted duplicate becomes an alias, append only. |
| Prediction accounting | `prediction_check.rs`, `round.rs:292-293` | `fixed = predicted ∩ passed`, `missed = predicted \ passed`, stored. |
| Keep gate | `round.rs:261-265`, `round.rs:338-343`, `selector.rs:29-34` | Keep only if utility > 0 and zero regressions, both selectors. |
| Manifest before evaluation | `round.rs:225-230` | `edit-manifest.json` fsynced before `evaluator.evaluate`. |
| Proposer / selector | `model_proposer.rs:17-34`, `selector.rs:45-79` | Full SIM + feedback + history; one repair turn; selector falls back to rule. |
| Continuation | `continue_run.rs:9-36`, `main.rs:1252-1353` | Copies problems/aliases/`nextId`, sets `carriedFrom`, writes target files. |
| Resume numbering | `main.rs:691-725`, loop at `main.rs:888` | Next round = max(ledger round, `rounds/` dir) + 1; no reuse. |
| Model-backed improve | `main.rs:717-980` | Baseline, `k` candidates, keep gate, per-round feedback. |
| Measurement project | `sim-lab/README.md` | 6 evolve / 4 heldOut cases with a recorded broken baseline and kept result. |

## 2. Verified gaps, ranked

**Status update, 2026-12-01:** gaps 1, 3, 4, and 5 were partially closed in the
same change set that produced this audit — `improve` refuses `heldOut`,
`run_round` refuses chat (`interactive`) ledgers, `sim show` prints
domain/policy per attempt, `improve` accepts `--max-sessions N` and preserves
`parent_run_id` on resume. The remaining work for each gap is stated below;
gaps 2, 6, 7, and 8 are untouched.

**1. Held-out is reachable by the optimizer (high · S) — RESOLVED.** `improve --split
heldOut` (`main.rs:736`) feeds that split's baseline to the proposer
(`main.rs:797-820`; `model_proposer.rs:91`), contradicting `docs/09` and
`README.md:520`. A split cited as generalization evidence cannot be the split
being optimized. **Fixed:** `improve --split heldOut` now exits 2 with a
verifier message before harness load or provider resolution; the runbook uses
`eval --split heldOut` after a pick instead.

**2. No independent gate after a pick (high · S).** The kept candidate is
scored only on the optimize split (`main.rs:580-597`); the attempt records that
report (`round.rs:278-302`) and `improve` prints success without a heldOut run
(`sim-lab/README.md` step 5 does it by hand). A rise on evolve can hide a
heldOut regression. Next: evaluate the kept harness on heldOut and record that
report before declaring it kept.

**3. SIM domains are unenforced at the write path (high · S) — MITIGATED.** `run_round`
loads any `--sim` ledger (`round.rs:157-162`) and `append_attempt` never checks
domain (`merge_policy.rs:51`); chat writes domain `interactive` into the same
namespace (`crates/harness-daemon/src/chat.rs:523`). A session ledger passed to
`improve` silently mixes work history with improvement claims, and `sim show`
omits per-attempt domain/policy (`main.rs:1190-1245`). **Fixed:** `run_round`
refuses `interactive` attempts before candidate work, and `sim show` prints
domain/policy. Remaining: warn when a continuation mixes unexpected coding
domains, and expose the refusal in the desktop SIM tab.

**4. No cost or quota guardrail (high · M) — PARTIALLY CLOSED.** `improve` prints a session
estimate (`main.rs:811-818`), persists `Budget::default()` (`main.rs:856`), and
has no cap or spend accumulator; each invocation re-runs the full baseline
(`main.rs:797`). `README.md` known limits confirm no hard quota. A mistyped
`--rounds` spends before ledger evidence. **Fixed:** `--max-sessions N` checks
the split's case count × (1 + rounds × k) before any proposal and exits with
both numbers. Remaining: accumulate actual sessions per round and stop mid-run
with the spend recorded in the manifest.

**5. Continuation/resume loses context and lineage (medium · S) — PARTIALLY
CLOSED.** `sim continue` writes a target ledger and manifest but there is no
`sim round`; the
next round is a separate `improve --run <target> --sim <target> --harness
<kept>` (`README.md:685-687`). That call starts with empty `history`
(`main.rs:886`), gets only a fresh baseline as feedback (`main.rs:819`), and
rewrote the manifest with `parent_run_id: None` (`main.rs:858`). Numbering is
fixed by `next_round`. **Fixed:** `improve` now preserves an existing
`parent_run_id`. Remaining: rebuild feedback/history from the ledger and add a
thin `sim round` wrapper so the target round is one command.

**6. Concurrent writers lose attempts (medium · M).** `save_atomic` prevents
torn reads but takes no lock (`record_io.rs:79-108`); `run_round` reads the
ledger at start (`round.rs:157`) and writes at the end (`round.rs:308`), so two
`improve` processes on one `--sim` overwrite each other. Both also create the
same round/candidate dirs (`round.rs:155`). The daemon has `flock` session locks
(`crates/harness-daemon/src/lock.rs:26,47`); the SIM path has none. Next: hold that
lock across the ledger read-modify-write and fail "ledger busy".

**7. A proposer failure hard-aborts an expensive run (medium · S).** After one
repair turn the proposer error propagates and `improve` returns `RUN_FAILED`
(`model_proposer.rs:17-34`; `main.rs:908-914`). The selector is tolerant
(`selector.rs:75-77`), the proposer is not. A transient provider error after
baseline and candidate evaluations kills the invocation; only a manual resume
recovers the work. Next: catch it in the round loop, write `outcome.json` with
`selected: null`, and stop with a summary.

**8. Evidence is single-model, single-host (low-medium · M).** All measured
numbers are one host and `deepseek-chat` on 2026-12-01 (`sim-lab/README.md`,
repeated at `README.md:415-455`); no second provider or hosted benchmark.
`provenance.policy` exists per attempt but nothing aggregates by policy or
host. Next: run baseline and improve on a second preset, add both rows.

## 3. Priority call

1. **Make heldOut a verifier** (gaps 1+2): every number depends on it being untouched and consulted.
2. **Cap spend** (gap 4): a flag typo must not multiply paid sessions with no
   abort path.
3. **Enforce domain separation** (gap 3): one `--sim` mistake silently poisons
   the ledger used for decisions, and the fix is cheap.

## 4. Roadmap

**Sprint 1 — measurement integrity.** `improve --split heldOut` refuses to
optimize; a post-pick heldOut eval is recorded before an attempt counts as kept;
`sim show` exposes heldOut pass/total and policy per attempt.
Acceptance: `improve --harness sim-lab/harness/lab-broken --rounds 2 --k 2
--selector rule`, then `jq '.problems[].attempts[-1] | {round,passed,total,
verifyReport}' .sim_harn/sim/<runId>.json` shows `verifyReport`, and `eval
--split heldOut --policy model --harness <kept> --repeat 3` writes a report
scoring at least the recorded baseline.

**Sprint 2 — spend and write safety.** `--max-sessions N` aborts before the
baseline and between rounds; the ledger write holds an advisory lock; a chat
(`interactive`) ledger is rejected.
Acceptance: two concurrent `improve` calls on one `--sim` yield one "ledger
busy" exit and an attempt count equal to one run; `improve --rounds 3
--max-sessions 1` exits before the "baseline" line; pointing `--sim` at a chat
ledger fails and leaves the file unchanged.

**Sprint 3 — generalization evidence.** A second provider's baseline and improve
results are recorded; ledger views expose domain/benchmark/policy per attempt.
Acceptance: `sim-lab/README.md` has two provider rows; `sim show <runId>` prints
those fields per attempt; heldOut report files exist for both providers under
`.sim_harn/evals/reports/`.

## 5. Operator runbook

From the repository root after `cargo build --release -p harness-cli`; `<runId>` is printed by `improve`/`sim continue`.

```sh
# Baseline: scripted, then model quality, then the heldOut guard.
./target/release/sim_harn eval --split evolve
./target/release/sim_harn eval --split heldOut --policy model --harness harness/coding-default --repeat 3
(cd sim-lab && ../target/release/sim_harn eval --split heldOut --policy model --harness harness/lab-broken --repeat 3)
# Rounds (evolve is default; rule is deterministic). The cap refuses a plan
# that would exceed it before the provider is called.
./target/release/sim_harn improve --harness harness/coding-default --rounds 2 --k 2 --selector rule --max-sessions 32
# Inspect ledger, run, and round artifacts.
./target/release/sim_harn sim show <runId>
./target/release/sim_harn inspect <runId>
jq . .sim_harn/runs/<runId>/rounds/1/outcome.json
diff -ru harness/coding-default .sim_harn/runs/<runId>/rounds/1/candidates/0/harness
# Verify the kept candidate off the optimize split.
./target/release/sim_harn eval --split heldOut --policy model --harness .sim_harn/runs/<runId>/rounds/1/candidates/0/harness --repeat 3
# Continue into a new arm, then run its first target round.
read -r TARGET LEDGER < <(./target/release/sim_harn sim continue --from <runId> --harness <kept> --domain coding_target)
./target/release/sim_harn improve --run "$TARGET" --sim "$LEDGER" --harness <kept> --rounds 1 --k 2 --selector rule
# Resume an interrupted run; numbering continues from next_round.
./target/release/sim_harn improve --run <runId> --sim .sim_harn/sim/<runId>.json --harness <last kept> --rounds 1 --k 2 --selector rule
```

Rollback: the base bundle is never mutated (`round.rs:203-205` applies
candidates under `rounds/<n>/candidates/<i>/harness`). Point `--harness` at the
previous candidate or original bundle and re-run; there is no revert subcommand.
The ledger is append-only: remove a bad attempt only by editing
`.sim_harn/sim/<runId>.json` (re-validated on load) or deleting that run's
files. `rm -rf .sim_harn` resets a scratch project, not a shared team root.
Caution: the continuation `improve --run "$TARGET"` rewrites the target manifest and drops `parent_run_id` (gap 5); the ledger's `carriedFrom` retains the link.
