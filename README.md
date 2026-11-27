# sim_harn

A coding-agent harness where every layer is inspectable: the assembled context,
the tool call, the sandbox execution, the guard decision, the verification
result, the trace, and the score.

Most agent codebases hide those things behind a chat abstraction. This one puts
them in a window and records them, because the hard problem is not calling a
model — it is knowing *why* a harness change helped, and whether it still helps
on a different model or task.

## The idea: SIM, and why the name

sim_harn borrows its shape from Google's **Self-Improvement Memory** paper
([arXiv 2611.18856](https://arxiv.org/abs/2611.18856), *Self-Improvement Memory
Enables Continual Recursive Self-Improvement*) and its **Continual Recursive
Self-Improvement** (CRSI) setting.

The paper's observation is blunt: an evolved harness can *regress* when moved to
another model. In their Opus→Gemini transfer, the Opus-evolved harness started
at 68.41 against Gemini's seed harness at 73.89. Continuing optimization on the
target model fixes some of that, but only if the optimizer knows what each
inherited edit was for. So they store the *improvement process*, not just the
harness:

- entries grouped by recurring **harness problem** (e.g. "premature completion"),
- each attempt keeps its **modification, rationale, predicted and observed
  outcomes**, and **provenance** (domain, benchmark, policy, round),
- the proposer sees the whole record, the selector uses it, and only the chosen
  edit is appended — including when it regresses or misses its prediction,
- with that record, continued optimization beats harness-only and
  root-cause-only continuation across datasets and models.

**How sim_harn maps onto it**

| paper | here |
|---|---|
| harness | context plan + tool interface + sandbox + loop + guards + verifiers |
| evolve / held-out sets | the workspace plus the deterministic eval suite |
| predicted vs observed outcome | run status, verifier exit codes, guard refusals, token/spend counters |
| provenance | model, policy (`scripted`/`model`), workspace, run trace id |
| proposer / selector | **not built** — prompts come from you, not from an optimizer |

Honest status: what exists today is the **harness and the evidence** a SIM record
needs — per-step traces with prompts and diffs, verification outcomes, guard
decisions, deterministic scores per checkout. The ledger that groups attempts by
root cause, the proposer/selector that edits the harness from that ledger, and
the cross-model transfer runs are the next layer. The name describes the target,
not a finished claim.

## What works today

- **Context assembly** — a deterministic `(events, config) → plan` with per-segment
  fates, a pinned recency ladder, head/tail truncation, and compaction written as
  an append-only record. The inspector shows token share, drop reasons, and the
  exact prompt; compile is sub-millisecond.
- **Tool interface** — six tools with hand-written schemas and strict validation
  (invented parameters are errors), parsing for OpenAI, Anthropic, and fenced
  calls, and a workspace-confined dispatcher.
- **Sandbox** — bubblewrap namespaces when available: read-only `/usr` and
  `/etc`, private `/tmp`, workspace bound read-write at its own path, network off
  by default, rlimits plus a wall-clock kill, and content-addressed workspace
  snapshots.
- **Loop** — observe/act/verify with turn, tool, context, token, time, and stall
  limits; nested sub-agents with their own budgets; a trace written as it runs.
- **Guards** — hard denials and approval-gated commands before execution, prompt
  redaction of credential shapes, and verifiers (e.g. `cargo check`) run inside
  the sandbox after edits, with failures fed back.
- **Model prompting** — OpenAI-compatible, Anthropic, and Gemini endpoints with
  presets for OpenAI, Anthropic, Gemini, OpenRouter, Groq, DeepSeek, Mistral,
  xAI, Together, and local Ollama; key stored at
  `~/.config/sim_harn/provider.json` (0600), retries with backoff on 429/5xx, a
  "test" call, and local endpoints that accept an empty key. Multi-turn sessions
  persist to `.sim_harn/sessions/`, and a run can be cancelled between steps.
  Tick **model** in the Loop tab and your prompt runs against the model with the
  tools; leave it off for the scripted demo.
- **Observability and evals** — JSONL traces per run (redacted prompt, tool args,
  diff, outcomes), a five-case deterministic suite over throwaway workspaces,
  score history, and a trace viewer.

`cargo test` covers every layer; the numbers live in the test output, not here.

## Run it

```sh
git clone https://github.com/StinkyCat0/sim_harn.git
cd sim_harn
./install.sh          # builds this checkout, installs binary + launcher
```

Then press **Super**, type `sim_harn`, Enter — or run `sim_harn desktop`.
Re-run `./install.sh` after pulling to rebuild from the new commit.
`./install.sh --uninstall` removes the binary, icon, and launcher.

From source, without installing:

```sh
cargo run -p harness-daemon -- desktop   # app window
cargo run -p harness-daemon -- serve     # http://127.0.0.1:7411
```

Desktop mode prefers a Chromium-family browser in `--app` mode with a private
profile; without one it opens the default browser and keeps serving until
Ctrl+C. `SIM_HARN_BROWSER` overrides the command, `SIM_HARN_PORT` the port.

## Prompt it

Open **Loop**, expand **model**, set the endpoint/model/key, press **save** then
**test**. Or:

```sh
curl -s -X POST http://127.0.0.1:7411/api/provider \
  -H 'content-type: application/json' \
  -d '{"kind":"openai","baseUrl":"https://api.openai.com/v1","model":"gpt-4o-mini","apiKey":"sk-..."}'
curl -s -X POST http://127.0.0.1:7411/api/provider/test
```

`kind` is `openai` (any `/chat/completions` endpoint), `anthropic`
(`/v1/messages`), or `gemini` (`:generateContent`). The panel lists presets —
DeepSeek is `https://api.deepseek.com/v1` with `deepseek-chat` or
`deepseek-reasoner` — and every field stays editable for a custom gateway.
Local endpoints (Ollama, vLLM) may omit the key.

Type a task, tick **model**, run. A session id is returned and reused for
follow-ups, so the next prompt sees the earlier turns and any recorded
compactions; **new** starts a fresh one. **cancel** stops the run at the next
step boundary (the in-flight request is not aborted). The report shows steps,
tool output, guard refusals, verifier results, and the trace id.

## Layout

| crate | role |
|---|---|
| `harness-core` | append-only event log and config |
| `harness-context` | deterministic plan, budget, recorded compaction |
| `harness-tools` | tool specs, call parsing, fs/search/shell dispatch |
| `harness-sandbox` | bubblewrap execution, limits, content snapshots |
| `harness-guard` | call policy, approvals, prompt redaction |
| `harness-loop` | agent loop, budgets, delegation, traces |
| `harness-provider` | OpenAI-compatible and Anthropic clients, model policy |
| `harness-eval` | deterministic five-case suite |
| `harness-daemon` | HTTP API and the inspector UI |

The binary is `sim_harn`; the library crates keep their `harness-` names.

## Env

| variable | meaning |
|---|---|
| `SIM_HARN_PORT` | serve port (default 7411) |
| `SIM_HARN_ROOT` | tool workspace (default cwd) |
| `SIM_HARN_BROWSER` | browser command for desktop mode |
| `SIM_HARN_SANDBOX_NET=1` | allow network inside the sandbox |
| `SIM_HARN_ALLOW_SHELL=0` | disable the shell tool |

## What is not done

Neither hidden nor hand-waved:

- **No token streaming.** A model call blocks until the full reply; the UI shows
  elapsed seconds. Cancellation is cooperative between steps, not an abort of
  the in-flight HTTP request.
- **Sessions have no browser.** History persists to `.sim_harn/sessions/` and
  the current id continues across reloads, but there is no list or transcript
  view, and old sessions are never pruned.
- **No SIM ledger or optimizer.** Traces and evals are the evidence; grouping
  attempts by root cause, recording predicted-vs-observed edits, and the
  proposer/selector loop are not implemented.
- **The eval suite scores machinery, not coding ability.** Five deterministic
  cases over fake workspaces; no hidden-test fixtures, no `pass@k`, no
  model-variance runs.
- **Approximate accounting.** Token counts are a calibrated character heuristic,
  not per-model tokenizers; no dollar pricing or spend ceiling.
- **Memory is flat.** Memos are assembled verbatim; no FTS or vector recall, no
  dedup, no salience.
- **Edits are host-side.** Only `shell` is namespaced; `write_file`/`edit_file`
  are path-confined but not sandboxed, and path checks have a TOCTOU window.
- **Approvals are static.** A blocked run must be re-issued with a prefix grant;
  there is no pause/resume gate or approval audit.
- **Guards are string matching.** They catch accidents, not adversaries; the
  sandbox is the real boundary.
- **Delegation is serial** in one workspace, with no merge/conflict handling.
- **Local only.** No auth, no multi-user, Linux-only sandbox, no crash recovery,
  no packaging beyond `install.sh`.

The order that would move it from working prototype to dependable agent:
streaming + session continuation → real fixtures with hidden tests in the eval
suite → the SIM ledger and a proposer/selector that edits harness config →
per-model tokenizers and spend caps.
