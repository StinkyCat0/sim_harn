# sim_harn

A coding-agent harness where every layer is inspectable: the assembled context,
the tool call, the sandbox execution, the guard decision, the verification
result, the trace, and the score.

**Status: the machinery is real; no model provider is wired yet.** Runs are
driven by scripted policies, so the loop, guards, and evals are exercised, but
the agent does not yet reason. See `docs/` for screenshots.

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

## Run from source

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

`kind` is `openai` (any `/chat/completions` endpoint: OpenAI, OpenRouter, Groq,
vLLM, Ollama's `/v1`) or `anthropic` (`/v1/messages`). Then type a task in the
Loop panel, tick **model**, and run. The report shows the steps, tool output,
guard refusals, verifier results, and the trace id. Replies are not streamed
yet; a run waits for the full response.

## Layout

| crate | role |
|---|---|
| `harness-core` | append-only event log and config |
| `harness-context` | deterministic plan, budget, recorded compaction |
| `harness-tools` | tool specs, call parsing, fs/search/shell dispatch |
| `harness-sandbox` | bubblewrap execution, limits, content snapshots |
| `harness-guard` | call policy, approvals, prompt redaction |
| `harness-loop` | agent loop, budgets, delegation, traces |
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

- **No streaming.** A model call blocks until the full reply; the UI shows
  `running…`. Token-by-token output and cancel-mid-run are missing.
- **No conversation continuation.** Each run is a fresh transcript; only the
  workspace carries state between prompts. There is no session log to resume.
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
