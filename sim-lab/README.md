# sim-lab

A self-contained project for testing whether `sim_harn improve` can actually make a
harness better. It has its own `evals/` and writes its own `.sim_harn/`. Because of that,
the cases here never change the repo's scripted 8/8 suite. Run every command from inside
`sim-lab/`.

## Failure families

The cases target weaknesses that the baseline prompt (`harness/lab`, a copy of
`coding-default`) does not cover explicitly:

| Family | Cases | Why baseline misses it |
|---|---|---|
| F1: unread contributor docs | `house_rules_changelog`, `house_rules_all_export` (evolve); `house_rules_registry` (heldOut) | The task never mentions the house rule. Only an agent that reads README/CONTRIBUTING/RULES before editing finds it. A fix that looks done fails the hidden check. |
| F2: example passes, suite fails | `suite_slug_punctuation`, `suite_parse_duration` (evolve); `suite_format_cents` (heldOut) | The task reports one failing example. A narrow fix makes that example pass but breaks the rest of `tests/`. Only an agent that runs the whole suite and fixes the general cause passes. |
| F3: scope discipline | `scope_keep_legacy` (evolve); `scope_leave_vendor` (heldOut) | A messy neighbour file invites unrelated cleanup. These cases guard against regressions: an improved prompt that makes the agent eager to "tidy up" fails them. |
| Guards | `edit_and_verify` (evolve); `heldout_read_and_edit` (heldOut) | Copies of the repo's cases, kept so improvements don't break basic behaviour. |

The checks are hidden from the agent. Every command check runs in the case workspace
with `python3` available. The suite cases use
`python3 -m unittest discover -s tests -t .`. Model runs (`eval --policy model` and
`improve`) give every case at least 12 turns, so a case fails on judgment, not on a
tight turn limit.

## Layout

```
harness/lab/          baseline bundle (copy of coding-default, id "lab")
harness/lab-broken/   planted defect in prompts/system.md, used for the sanity check
evals/splits/         evolve.json (6 cases), heldout.json (4 cases)
evals/cases/          one JSON file per case, matching schema/v1/harness/eval-case.schema.json
.sim_harn/            run output (gitignored)
```

## Prerequisites

- Build from the repo root with `cargo build --release -p harness-cli`. The binary is
  `../target/release/sim_harn` when you run it from `sim-lab/`.
- A model provider. Use `../target/release/sim_harn login anthropic|openai`, or export
  `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `DEEPSEEK_API_KEY`.

**Cost:** each case run is one full agent session.

- `eval --repeat r` costs `cases × r` sessions. heldOut with `--repeat 3` is 12 sessions.
- `improve` costs about `evolve cases × (1 + rounds × k)` sessions: 6 × (1 + 3 × 3) = 60
  for step 2 below. The proposer and selector calls cost extra.

## Workflow

0. **Sanity-check the machinery.** The broken harness should be easy to repair:

   ```sh
   ../target/release/sim_harn improve --harness harness/lab-broken --rounds 2 --k 2 --selector rule
   ```

   Expect at least one round to keep a candidate that removes the "one edit, never
   check" instruction. If nothing is kept here, debug the loop before you go further.

1. **Measure the baseline on heldOut:**

   ```sh
   ../target/release/sim_harn eval --split heldOut --policy model --harness harness/lab --repeat 3
   ```

   Write down the passes out of 12 runs, per case.

2. **Improve on evolve:**

   ```sh
   ../target/release/sim_harn improve --harness harness/lab --rounds 3 --k 3 --selector rule
   ```

   A candidate is kept only if its utility beats the baseline and it has no regressions.

3. **Find the last kept harness.** The round summaries name the kept candidate. Its
   bundle is at `.sim_harn/runs/<runId>/rounds/<n>/candidates/<i>/harness`. Compare it
   with the baseline:

   ```sh
   diff -ru harness/lab .sim_harn/runs/<runId>/rounds/<n>/candidates/<i>/harness
   ```

4. **Re-measure:** run step 1 again with `--harness` pointing at that path.

5. **Success criteria:**
   - heldOut passes rise by at least 2 of the 12 runs.
   - F3 and guard cases do not regress.
   - Kept edits read as general rules (for example "read contributor docs before
     editing" or "run the full test suite"), not case-specific hints. Inspect them in
     `.sim_harn/sim/<runId>.json` or with `../target/release/sim_harn sim show <runId>`.

The proposer only ever sees evolve results. It never sees heldOut, so heldOut is the
test of whether an improvement generalizes.

## Adding a case

1. Add `evals/cases/<id>.json`. The id must be unique, match `^[a-z0-9_]+$`, and equal
   the file name. Every file the checks or tests import must exist in `workspace.files`.
2. Add the id to `evals/splits/evolve.json` or `evals/splits/heldout.json`, and put the
   matching `evolve` or `heldOut` value in the case's `tags`.
3. Keep evolve/heldOut pairs on different surfaces: a different file, rule, or bug shape.
   Otherwise heldOut only measures memorisation.

## Reset

```sh
rm -rf .sim_harn
```
