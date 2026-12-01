# sim-lab

A self-contained project for testing whether `sim_harn improve` can actually make a
harness better. It has its own `evals/` and writes its own `.sim_harn/`. Because of that,
the cases here never change the repo's scripted 8/8 suite. Run every command from inside
`sim-lab/`.

## Failure families

The cases target three failure families. With a strong model, the baseline prompt
(`harness/lab`, a copy of `coding-default`) already handles all of them, which is why
`lab` is a saturation guard and not where to look for a rise. `harness/lab-broken`
plants an instruction that the families expose, so it is the measurable starting point.

| Family | Cases | What the family tests |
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
harness/lab-broken/   planted defect in prompts/system.md, the measurable baseline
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
- `improve` costs about `evolve cases × (1 + rounds × k)` sessions. The 6-case evolve
  split with `--rounds 2 --k 2` is 6 × (1 + 2 × 2) = 30 sessions; with
  `--rounds 3 --k 3` it is 60. The proposer and selector calls cost extra.

## Workflow

The measurable start is `harness/lab-broken`, which fails 9 of the 12 heldOut runs.
`harness/lab` is a saturation guard: a strong model already passes it 12/12, so it has
no headroom and cannot show a rise. Measure both before changing anything.

### Measured (reference)

Measured on this host on 2026-12-01 with `deepseek-chat`, `--repeat 3`:

| Measurement | Command (from `sim-lab/`) | Result |
|---|---|---|
| Broken baseline, heldOut | `../target/release/sim_harn eval --split heldOut --policy model --harness harness/lab-broken --repeat 3` | 3/12 |
| Saturation guard, heldOut | `../target/release/sim_harn eval --split heldOut --policy model --harness harness/lab --repeat 3` | 12/12 |
| Improve from broken | `../target/release/sim_harn improve --harness harness/lab-broken --rounds 2 --k 2 --selector rule` | evolve baseline 2/6; round 1 kept candidate 0 at 6/6; round 2 proposed no candidates |
| Kept candidate, heldOut | `../target/release/sim_harn eval --split heldOut --policy model --harness <kept path> --repeat 3` | 12/12 |

The broken baseline's 3/12 is per case: `house_rules_registry` 0/3,
`suite_format_cents` 1/3, `scope_leave_vendor` 1/3, `heldout_read_and_edit` 1/3. The
kept candidate scored 12/12 on the same four heldOut cases. Round 2 stopped because the
baseline was already perfect on evolve, so the proposer had nothing to improve.

1. **Measure the starting baseline on heldOut** (`lab-broken`):

   ```sh
   ../target/release/sim_harn eval --split heldOut --policy model --harness harness/lab-broken --repeat 3
   ```

   Write down the passes out of 12 runs, per case. This is the number to beat.

2. **Check the saturation guard on heldOut** (`lab`):

   ```sh
   ../target/release/sim_harn eval --split heldOut --policy model --harness harness/lab --repeat 3
   ```

   Expect 12/12. If it is not saturated, the cases or model changed; do not treat a
   `lab` result as evidence of progress.

3. **Improve on evolve, starting from the broken harness:**

   ```sh
   ../target/release/sim_harn improve --harness harness/lab-broken --rounds 2 --k 2 --selector rule
   ```

   The reference run above used two rounds and two candidates per round. A candidate
   is kept only if its utility beats the baseline and it has no regressions. When a
   round proposes no candidates because the baseline is already perfect, stop.

4. **Find the last kept harness.** The round summaries name the kept candidate. Its
   bundle is at `.sim_harn/runs/<runId>/rounds/<n>/candidates/<i>/harness`. Compare it
   with the broken baseline:

   ```sh
   diff -ru harness/lab-broken .sim_harn/runs/<runId>/rounds/<n>/candidates/<i>/harness
   ```

5. **Re-measure the kept harness:** run step 1 again with `--harness` pointing at that
   path, and run step 2 again to confirm the guard still passes 12/12:

   ```sh
   ../target/release/sim_harn eval --split heldOut --policy model --harness .sim_harn/runs/<runId>/rounds/<n>/candidates/<i>/harness --repeat 3
   ```

6. **Success criteria:**
   - The kept harness raises `lab-broken` heldOut by at least 2 of the 12 runs (for
     example 3/12 to 5/12 or better). The reference loop went from 3/12 to 12/12.
   - The `lab` guard stays at 12/12 on heldOut.
   - No F3 or guard case regresses: `scope_keep_legacy`, `scope_leave_vendor`,
     `edit_and_verify`, `heldout_read_and_edit`.
   - Kept edits read as general rules (for example "read contributor docs before
     editing" or "run the full test suite"), not case-specific hints. Inspect them in
     `.sim_harn/sim/<runId>.json` or with `../target/release/sim_harn sim show <runId>`.

A saturated baseline cannot show a rise because it already passes every run: its
heldOut score can only stay at 12/12 or fall, and a fall is a regression, not progress.
That is why the recovery direction starts from `lab-broken`. The proposer only ever
sees evolve results. It never sees heldOut, so heldOut is the test of whether an
improvement generalizes.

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
