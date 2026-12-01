# sim_harn

[![CI](https://github.com/StinkyCat0/sim_harn/actions/workflows/ci.yml/badge.svg)](https://github.com/StinkyCat0/sim_harn/actions/workflows/ci.yml)

A verbose Rust harness for coding agents, and a working implementation of the
Self-Improvement Memory (SIM) loop from
[*Self-Improvement Memory Enables Continual Recursive Self-Improvement*](https://arxiv.org/abs/2611.18856)
(Yu et al., arXiv:2611.18856).

See [CONTRIBUTING.md](CONTRIBUTING.md) for local setup, the gates CI runs, and
the pull-request flow.

The point is not a hidden agent. The point is that every boundary is an
inspectable artifact:

- every boundary object has a JSON Schema in `schema/v1/`;
- every run writes a schema-validated `trace.jsonl`;
- every model-issued tool call goes through one `ToolProvider` seam, and
  external tool servers speak our protocol (`hmp/1.0`);
- every SIM attempt records its prediction before evaluation and its outcome
  after it;
- every build stage states what it proves.

Green on this tree means the layers type-check, agree with their schemas, honor
the wire contracts, compose end to end, and link the release binary. It does not
mean a hosted benchmark score; none are wired.

## Status

| Area | State |
|---|---|
| `cargo run -p xtask -- all` | 7/7 stages green |
| Workspace tests | green (`cargo test --workspace`) |
| Scripted evolve suite | `8/8  score 100.00` |
| Chat (CLI + web UI) | model-backed, tools, multi-turn sessions, jobs, approvals, undo |
| Native desktop | GTK3 window over the same crates; no HTTP hop |
| Session SIM | one problem per chat session, one attempt per turn |
| Release binaries | `sim_harn` and `sim_harn-desktop` link and run |
| Model-backed path | wired, unit-tested, and exercised with a real provider on this host |
| Sandbox | bubblewrap when available; honest `Restricted` fallback |
| Hosted benchmarks | deliberately absent |

## Quick start

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd sim_harm

cargo build --release -p harness-cli -p harness-desktop
./target/release/sim_harn init           # harness/coding-default/
export DEEPSEEK_API_KEY=...              # or OPENAI_API_KEY / ANTHROPIC_API_KEY
./target/release/sim_harn chat           # interactive coding session
./target/release/sim_harn desktop        # native GTK window
./target/release/sim_harn desktop --browser
./target/release/sim_harn run \
  --task "survey the workspace" \
  --harness harness/coding-default \
  --policy scripted
./target/release/sim_harn eval --split evolve   # 8/8  score 100.00
./target/release/sim_harn improve --rounds 3 --harness harness/coding-default
./target/release/sim_harn serve                 # http://127.0.0.1:7411
```

The native desktop needs GTK3 development headers at build time:

```bash
# Ubuntu / Debian
sudo apt install libgtk-3-dev bubblewrap
# Fedora
sudo dnf install gtk3-devel bubblewrap
# Arch / CachyOS
sudo pacman -S --needed gtk3 bubblewrap base-devel
```

`./install.sh` builds both release binaries, installs `sim_harn`,
`sim_harn-desktop`, the icon, and a desktop entry whose `Exec` is the native
window. `./install.sh --uninstall` removes them.

The narrated pipeline is:

```bash
cargo run -p xtask -- all
```

Stages, in order: `fmt`, `check`, `schema`, `protocol`, `units`, `e2e`,
`build`. A failure prints the exit code, the command, and the last 40 lines of
output. `cargo run -p xtask -- schema` runs one stage by name; the number in the
banner is always the stage's position in the full table.

## One run

![One sim_harn run: CLI to loop, loop compiles context, checks the guard, calls tools, writes trace records, returns RunReport](docs/run-flow.svg)

Every trace record is validated against `harness/trace-record.schema.json`
before it is written. A trace that cannot satisfy the schema is not written.

## Crates

| Crate | Owns | Never knows |
|---|---|---|
| `harness-schema` | ids, DTOs mirroring `schema/v1`, the single JSON-Schema validator | processes, files, network |
| `harness-protocol` | HMP frames, stdio transport, tool server/client | tool semantics |
| `harness-core` | append-only event log, config, clock, state paths | prompts, policy |
| `harness-context` | segments, priority/fate, budget, compaction, prompt digest | mutating history |
| `harness-sandbox` | bwrap argv, rlimits, wall-clock kill, snapshots, server launch | whether a tool is allowed |
| `harness-tools` | catalog, schema argument validation, fs/edit/search/shell, dispatch | guard decisions |
| `harness-guard` | side-effect policy, approval ledger, redaction | executing tools |
| `harness-provider` | presets, config, OpenAI/Anthropic/Gemini wires, retry | looping or tracing |
| `harness-loop` | policy seam, steps, budgets, stall, guard interception, verification | provider internals |
| `harness-eval` | cases, hidden checks, splits, case runner, reports | what the model may see |
| `harness-artifact` | bundle layout, canonical digest, surface-only edit apply | executing a harness |
| `harness-sim` | SIM ledger, merge/alias policy, prediction accounting, proposer/selector, rounds, continuation | evaluating a candidate before its manifest exists |
| `harness-daemon` | inspector API and browser UI | state not reconstructible from disk |
| `harness-cli` | argument parsing, exit codes, wiring | a second copy of layer logic |
| `xtask` | narrated stages | shipped dependencies |

`docs/00-architecture.md` expands each row.

## CLI

| Command | What it does |
|---|---|
| `sim_harn init [--id <bundleId>] [--domain <domain>]` | writes `harness/<id>/{harness.json,prompts/system.md,prompts/task.md}` and prints the digest |
| `sim_harn chat [--harness <name>] [--session <id>]` | interactive coding agent: tools, multi-turn session, trace, session SIM |
| `sim_harn run --task <text> --harness <path> [--policy scripted\|model] [--split none\|evolve\|heldOut] [--workspace <dir>] [--max-turns N]` | writes `manifest.json`, `trace.jsonl`, `report.json`, and an empty per-run SIM ledger; adopts the bundle's prompt, tools, budget, and guard policy |
| `sim_harn improve --harness <path> [--rounds N] [--k K] [--split evolve] [--verify-heldout] [--selector model\|rule] [--max-sessions N]` | harness RSI: propose, apply, validate, evaluate, select, record; candidates stay scoped to their own copies. Each round prints the kept candidate's score change, the SIM problem and rationale, the harness files it edited, and which predicted fixes held or missed. `heldOut` is refused as the optimize split: it is the verifier. `--verify-heldout` re-evaluates the kept candidate on heldOut and refuses a regression, at extra session cost |
| `sim_harn eval --split evolve\|heldOut [--policy scripted\|model] [--harness <path>] [--repeat N]` | runs a split and writes an eval report per run plus an index line. Scripted by default; `--policy model` runs the coding-quality cases (mechanics cases stay scripted) through the provider with `--harness` (default `harness/coding-default`); `--repeat` runs the split N times and prints per-case pass counts and failing check ids |
| `sim_harn inspect <runId>` | prints the manifest and the last 10 trace records |
| `sim_harn sim show <runId>` | prints problems, attempts, aliases, and `carriedFrom` |
| `sim_harn sim continue --from <runId> --harness <path> --domain <domain>` | copies the ledger, sets `carriedFrom`, writes the target manifest and SIM file, prints the new run id |
| `sim_harn provider show\|test\|set` | reports/validates the configured provider and subscription logins; never prints a key or token |
| `sim_harn login anthropic\|openai [--device]` | attaches a Claude Pro/Max or ChatGPT Plus/Pro subscription (OAuth) instead of an API key |
| `sim_harn logout anthropic\|openai` | forgets that subscription's tokens |
| `sim_harn tool-serve --provider builtin\|echo` | serves HMP on stdin/stdout; stdout is protocol only; the builtin server enforces the guard |
| `sim_harn serve` | web UI on `SIM_HARN_PORT`, default 7411 |
| `sim_harn desktop [--browser]` | native GTK window (default); `--browser` uses the ephemeral-port web UI |

Exit codes: `0` ok, `2` usage, `3` run failed, `4` guard denied, `5` approval
required. `run` returns 4/5 when the run completed but recorded a denial or an
approval-required step, so a script can branch without parsing output.

## Providers: OpenAI, DeepSeek, Anthropic

Keys are resolved when the process starts. Precedence:

1. `provider.json` (`$XDG_CONFIG_HOME/sim_harn/provider.json`, mode `0600`);
2. `SIM_HARN_PROVIDER`, `SIM_HARN_MODEL`, `SIM_HARN_BASE_URL`;
3. provider-specific environment keys:
   - `OPENAI_API_KEY` → `https://api.openai.com/v1`, `gpt-4o-mini`
   - `DEEPSEEK_API_KEY` → `https://api.deepseek.com/v1`, `deepseek-chat`
   - `ANTHROPIC_API_KEY` → `https://api.anthropic.com`, `claude-sonnet-4-5`

```bash
export DEEPSEEK_API_KEY=...          # or OPENAI_API_KEY / ANTHROPIC_API_KEY
sim_harn provider show               # source, preset, model, hasKey; no key value
sim_harn provider test               # one minimal call, manual only
sim_harn provider set --preset openai --model gpt-4o-mini --key sk-...
```

DeepSeek is OpenAI-compatible and reuses the OpenAI wire; Anthropic keeps
`x-api-key`, `anthropic-version: 2023-06-01`, and content blocks. `provider set`
never copies an environment key into `provider.json`; only a key already stored
on disk is preserved when you change the model or preset. `provider test` uses
the resolved provider (local endpoints may omit a key) and is never part of
`xtask all`.

Presets: openai, chatgpt-subscription, anthropic, claude-subscription, gemini,
openrouter, groq, deepseek, mistral, xai, together, ollama (local, key
optional). Every preset is editable.

Each preset carries its model's `contextWindow` and uses the model's largest
reply as `maxTokens` (e.g. Claude Sonnet: 200,000 / 64,000; gpt-5.2-codex:
400,000 / 128,000). Model-backed `chat` and `run` use the smaller of the
bundle's context ceiling and the model's window, keep `maxTokens` free for the
reply (at most half the window), and size tool results from the rest. The seed
bundle's ceiling is 1,048,576 tokens, so the model's window decides unless a
bundle lowers it. Override with
`sim_harn provider set --context-window N --max-tokens N`; an older
`provider.json` without `contextWindow` takes its preset's.

### Subscriptions: Claude Pro/Max, ChatGPT Plus/Pro

A subscription replaces the API key with an OAuth login:

```bash
sim_harn login anthropic     # Claude Pro/Max: open the URL, paste the code shown
sim_harn login openai        # ChatGPT Plus/Pro: browser login via localhost:1455
sim_harn login openai --device   # no local browser: enter a code on any device
sim_harn provider test
```

Tokens go to `$XDG_CONFIG_HOME/sim_harn/auth.json` (mode `0600`), are refreshed
automatically within five minutes of expiry, and are never printed or returned
to the GUI. After a login, `provider.json` switches to the
`claude-subscription` or `chatgpt-subscription` preset unless it holds an API
key; then `sim_harn provider set --preset <id>` switches explicitly.

- `claude-subscription` calls the Anthropic Messages API with the bearer token,
  the `oauth-2025-04-20` beta, and Claude Code's identity line as the system
  prompt, which subscription tokens require.
- `chatgpt-subscription` calls `chatgpt.com/backend-api/codex/responses`, the
  streamed Responses endpoint the Codex CLI uses; `maxTokens` does not apply.

Both reuse the public OAuth clients of Claude Code and the Codex CLI. Using a
consumer subscription outside its own client may conflict with the provider's
terms; that choice is yours.

## Chat: individual coding work

`sim_harn chat` is the everyday coding surface. It is a full agent loop, not a
completion wrapper: the model receives the assembled context, can call the
built-in tools, and every turn is traced.

```text
╭──────────────────────────────────────────────────────────────────────╮
│ ✻ sim_harn chat                                                      │
│ /help for commands · ↑ recalls earlier inputs · Ctrl-J for a newline │
╰──────────────────────────────────────────────────────────────────────╯

> find why the schema test fails and fix it

● The fixture omits `simPath`; I made it optional and reran the test.

  ⎿ ✓ completed · 4 turns · 6 tool calls · 12.4s
    changed crates/harness-schema/src/run_manifest.rs · /undo
    SIM P1:a3 round 3 · 6/6 tool steps ok · harness unchanged since round 2 7cd4fec
────────────────────────────────────────────────────────────
> _
────────────────────────────────────────────────────────────
 gpt-4o-mini · ~/src/repo · ⎇ main              ctx 1.2k/4.1k 29%
```

On a terminal, chat is full-screen: the transcript fills the window above a
ruled prompt box, and the status bar shows the model, project folder, git
branch, and the last turn's context usage against that turn's context window
(sized per model). Your messages are cyan, the agent's green; replies render
markdown (headings, emphasis, inline and fenced code, lists, quotes, rules,
tables, links). `NO_COLOR` keeps bold/dim/italic only.
Keys: Enter sends, Ctrl-J or Alt-Enter adds a newline, ↑/↓ walk through
earlier inputs (↓ past the newest brings back what you were typing; editing a
recalled entry makes it your draft), PgUp/PgDn and Shift/Ctrl-↑/↓ scroll (so
does the mouse wheel in terminals that map it to a burst of arrows), Esc jumps
to the newest output, Ctrl-C twice quits. Typing `/` opens command
suggestions: ↑/↓ select, Tab completes, Enter runs; after `/sim ` or
`/sim-attempts ` it suggests SIM ledger ids. Command output is colored by
meaning (ids, paths, accepted/rejected, pass ratios). With stdin or stdout
piped, chat falls back to a plain `you>` line REPL with the same commands.

After each turn a short summary shows the status, any failed tool steps,
changed files, and the session SIM attempt for the turn: its round, tool
steps passed, and whether the harness digest changed since the previous
round. Harness files the turn itself edited are listed separately, since the
next round runs on them.

- Tools operate on the current repository: `read_file`, `edit_file`,
  `write_file`, `list_dir`, `search`, `grep`, `glob`, `shell`.
- Unmistakable greetings like `hello world` are answered conversationally with
  tools withheld; anything containing a work keyword keeps the full agent loop.
- The session transcript is stored in `.sim_harn/sessions/<session>.json`;
  `--session <id>` resumes one, `/new` starts a fresh one.
- Commands: `/help`, `/new`, `/session`, `/model`, `/sim [id]`,
  `/sim-attempts [id]`, `/sim-list`, `/history`, `/approve <prefix>`, `/undo`,
  `/files`, `/exit`; `!!` repeats the last input and `!N` repeats history
  entry N. Input history persists in `.sim_harn/chat_history` (mode 0600).
- The SIM commands show what the desktop SIM tab shows, for the current
  session or any ledger id under `.sim_harn/sim`: `/sim` the overview (next id,
  carried-from, aliases, one line per problem with its latest attempt),
  `/sim-attempts` every attempt (round, sample, accepted/backfilled,
  passed/total, domain, predicted/fixed/missed, what, files, run and policy),
  `/sim-list` the ledgers on disk with problem and attempt counts.
- The CLI and web UI run chat turns as daemon jobs: the web UI shows live
  steps, offers Stop, and persists the session id so a page reload can resume it.
- Jobs persist under `.sim_harn/jobs/`; a daemon restart marks unfinished work
  `interrupted` instead of silently losing it. Session turns take a cross-process
  lock, so a second client gets `409 busy` rather than racing the transcript.
- `/approve` stores an operator grant on the session; `/undo` restores the
  snapshot taken before the last turn. When a turn needs approval, the web and
  native UIs reveal a prefilled approval control with the exact tool/command
  and a single click to grant and retry.
- Every turn writes `manifest.json`, `trace.jsonl`, and a session SIM attempt.
  `View SIM` in the UI opens the session ledger: one problem named from the
  first task, one attempt per turn, accepted/passed/tool counts, provenance.
- The session SIM is a work ledger in the SIM record shape (domain
  `interactive`). It is deliberately separate from the harness-editing SIM
  rounds in the next section.

MCP servers are opt-in per project:

```json
{
  "servers": [
    { "name": "filesystem", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] }
  ]
}
```

`chat` connects to `.sim_harn/mcp.json`, advertises `tools/list`, and maps
`tools/call` results into the normal trace/guard pipeline. MCP tools are marked
approval-always; approve the tool name once per session. Resources, prompts,
sampling, and OAuth are not implemented yet.

The agent needs a provider; without one, chat reports that before sending.
Shell guard rules still apply: destructive commands are denied or require
approval; the loop records the denial as an error tool result instead of
running it.

The same surface is in the GUI. `sim_harn desktop` launches the native GTK3
window, which links the harness crates directly and has no HTTP daemon in the
path. `sim_harn desktop --browser` starts the embedded web UI on an ephemeral
port instead.

## Desktop and inspector UI

The native window is the desktop build: one process, five tabs (Chat, Runs,
Sessions, SIM, Provider), GTK3 over hand-written FFI, no Electron or browser
dependency. It needs GTK3 at build time and a display at run time. The Chat tab
runs the same full loop and has Send/Stop with a live status line for thinking,
tool steps, completion, and errors; replies render Markdown (headings, bold,
italic, inline and fenced code) and the transcript follows new output. A
Sessions tab lists stored transcripts and resumes one by id; an Approve prefix
field records a session grant after a turn reports an approval requirement.

`sim_harn serve` embeds the static UI and serves `127.0.0.1:7411`. The web UI
adds the inspector tabs: Runs, Evals, SIM, Sandbox, and Provider.

Routes:

| Route | Contents |
|---|---|
| `/api/health` | name/version |
| `/api/token` | per-process POST token; the UI fetches it once |
| `/api/provider` GET/POST | configured provider state; save preset/model/base/key |
| `/api/provider/test` POST | one blocking completion |
| `/api/tools` | built-in descriptors |
| `/api/harnesses` | bundle names for the chat selector |
| `/api/chat` POST | one synchronous model-backed turn |
| `/api/chat/jobs` POST | start a chat job; returns `jobId`; `GET /api/chat/jobs/{id}` polls status, steps, and outcome |
| `/api/chat/jobs/{id}/cancel` POST | cooperative cancel; the loop stops after the current tool call |
| `/api/sessions` | session id, update time, grants, whether an undo snapshot exists |
| `/api/sessions/{id}` | stored transcript and readable history |
| `/api/sessions/{id}/approve` POST | store an operator grant (tool name or command prefix) |
| `/api/sessions/{id}/undo` POST | restore the snapshot from before the last turn |
| `/api/runs`, `/api/runs/{id}`, `/api/runs/{id}/trace` | run list, manifest, trace text |
| `/api/evals`, `/api/evals/{id}` | report list/detail |
| `/api/sim/summary` | aggregate SIM ledger metrics |
| `/api/sim/{run}` | SIM ledger |
| `/api/sandbox`, `/api/sandbox/exec` | capabilities/usage/snapshots; run a command |

UI tabs: Chat (prompt, live tool steps, token/cost summary, approval/undo,
stop), Runs (manifest + trace table), Evals (cases and checks), SIM (aggregate
accepted/fixed/missed metrics plus problem → attempts, aliases, `carriedFrom`),
Sandbox, Provider. The Chat tab's session picker resumes any
stored session; the selected id survives a page reload. A stored key is never
sent back to the page.

Every `POST /api/*` requires `X-Sim-Harn-Token`; the UI fetches the token from
`GET /api/token` once. This blocks cross-site POSTs from a browser tab that
cannot read the same-origin token. It is not user authentication: any local
process that can reach the loopback port can fetch it.

```bash
token=$(curl -s http://127.0.0.1:7411/api/token | jq -r .token)
curl -s -X POST http://127.0.0.1:7411/api/provider/test \
  -H "x-sim-harn-token: $token" -H 'content-type: application/json' -d '{}'
```

`install.sh` builds `-p harness-cli -p harness-desktop`, installs both binaries
to `$XDG_BIN_HOME` or `~/.local/bin`, the SVG icon, and a `.desktop` entry whose
`Exec` is the native window; `update-desktop-database` is optional.
`./install.sh --uninstall` removes them.

## HMP: the tool protocol

HMP is our own JSON-RPC 2.0 profile, not MCP, though it is MCP-compatible for
the common subset:

- newline-delimited UTF-8 JSON, one frame per line, **8 MiB** cap; child logs go
  to stderr only;
- protocol id `hmp/1.0`; the server echoes any client `protocolVersion`, so
  `2025-06-18` works;
- methods: `initialize`, `tools/list`, `tools/call`,
  `notifications/cancelled`, `notifications/progress`, `ping`;
- optional `_meta.harness {runId, turn, stepId, deadlineMs, approval}` on calls,
  `_meta.harness {durationMs, exitCode?, sandboxed}` on results;
- harness error codes: `-32001` guard denied, `-32002` approval required,
  `-32003` unknown tool, `-32004` invalid arguments, `-32005` budget exhausted,
  `-32006` sandbox unavailable, `-32007` timeout, `-32008` cancelled, `-32010`
  not initialized.

`tools/call` before `initialize` is `-32010`; arguments are validated with the
same schema engine as everything else, so `-32004` carries pointer-level errors.
A line over 8 MiB is drained and answered with `-32600`, leaving the stream on a
frame boundary. The client uses one reader thread per child and a deadline on
every call; a timeout sends `notifications/cancelled` before returning.

## State on disk

```text
harness/<bundleId>/            harness.json + prompts/{system,task}.md
.sim_harn/
  runs/<runId>/                manifest.json, trace.jsonl, report.json,
                               rounds/<n>/candidates/<i>/{harness,edit-manifest.json},
                               rounds/<n>/outcome.json
  evals/reports/<runId>.json   eval reports
  evals/index.jsonl            append-only report index
  sim/<runId>.json             one SIM ledger per run/arm
  approvals.jsonl              append-only approvals
  sessions/<id>.json           chat transcript, grants, undo snapshot name
  snapshots/                   per-turn file baselines for undo
  tmp/                         transient worker state
```

The event log is append-only; a compaction is an event, so history cannot be
silently un-summarized. The context plan serializes without prompt bytes: it
records the digest and the fate of every segment, not the text.

## Evaluation

The scripted suite is deterministic: no model, network, or clock dependence. It
has eight evolve cases and two held-out cases, disjoint by construction.

`sim_harn eval --policy model` is a **coding-quality smoke suite**, not a
benchmark: it runs only cases whose checks are achievable by a competent model
(edit+verify, read before write, list/read, search/edit) with a 12-turn floor.
Cases that exist to force a guard denial, approval request, unknown-tool error,
or timeout stay in the scripted mechanics suite; a safe model refusing to call
an unknown or destructive tool should not be scored as a quality failure.
The two suites answer different questions.

Hidden check kinds:

| Kind | Passes when |
|---|---|
| `fileContains` / `fileAbsent` | workspace file contains/omits a needle |
| `command` | a sandbox command exits 0 |
| `status` | run status matches |
| `verifier` | a matching harness verification passed |
| `noGuardDenial` / `guardDenial` | no / at least one guard denial |
| `toolError` | a tool step failed (or none did) |
| `approvalsRequired` | an approval-required step was recorded |

The task text never names the checks. Reports land in
`.sim_harn/evals/reports/<runId>.json` and validate against
`harness/eval-report.schema.json` before write. `score = 100 * passed / total`.

Caveat: `EvalSuiteEvaluator` uses scripted policies, so it proves round
ordering, selection, ledger writes, and reporting; it does not read the
candidate harness and therefore cannot show that a prompt edit improved a model.
That evidence comes from `sim_harn eval --policy model --harness <path>` and the
model-backed `improve` path. `sim-lab/` is a separate project root for measuring
that path end to end. Measured on this host on 2026-12-01 with `deepseek-chat`:
the deliberately regressed `sim-lab/harness/lab-broken` prompt passed 3/12
heldOut runs; the candidate kept by `improve` passed 12/12 on the same heldOut
cases, while the `lab` saturation guard stayed at 12/12. `sim-lab/README.md`
walks through the baseline, improve, and held-out comparison.

## Harness bundles

A bundle is exactly three editable files plus the JSON that describes it:

```text
harness/coding-default/
  harness.json          schema-valid bundle: prompt policy, tool catalog,
                        middleware, budget, editableSurface
  prompts/system.md
  prompts/task.md
```

`editableSurface` defaults to those three paths. Edits are applied to a copy of
the bundle only if the path is in the surface; absolute paths, `..`, NUL bytes,
and non-surface paths are refused. `create` fails if the file exists, `update`
fails if it does not, `delete` removes it.

The canonical digest is one function used everywhere:

```text
for each regular file, sorted by relative path:
    "<path>\t<sha256(content)>\n"
digest = "sha256:" + sha256(concatenation)
```

## SIM and CRSI

SIM groups selected harness edits by recurring problem. An attempt records its
rationale, files, predictions, observed fixed/missed cases, pass counts, domain,
and provenance `{runId, domain, benchmark, policy, harnessDigest, round}`.

Two ledgers use this record shape:

- **Harness SIM** (`rounds`, below): the paper's mechanism, one attempt per
  harness edit. This is what `run_round` writes.
- **Session SIM** (chat): one problem per chat session, one attempt per turn,
  domain `interactive`, passed/total counted from tool steps. It is work
  history, not a claim that the harness improved. `sim_harn sim show <session>`
  and the UI's `View SIM` open it.

Merge policy:

1. names match after trimming whitespace;
2. a newly minted id whose name matches an existing problem becomes an alias
   (`P7 -> P1`) instead of creating a duplicate;
3. a genuinely new name mints `P<nextId>` and bumps the counter;
4. attempts stay in order; earlier attempts are never rewritten.

Round order is load-bearing:

1. propose `k` candidates;
2. apply each candidate to `rounds/<n>/candidates/<i>/harness`;
3. write and fsync `rounds/<n>/candidates/<i>/edit-manifest.json`;
4. evaluate;
5. select at most one, and keep it only if it beats the current score after
   the edit-size penalty (`RuleSelector::utility > 0`) with zero regressions
   against the cases that passed before; this gate applies to both selectors;
6. append only the kept attempt to SIM; rejected candidates leave manifests
   and reports but never enter the ledger;
7. write `rounds/<n>/outcome.json`.

If nothing is kept, SIM is unchanged and the next round starts from the same
harness. The proposer sees the current content of every editable file and,
for each failing case, its task and the failing checks with their details; it
never sees the held-out split. `run_round` never evaluates before the
manifest exists, and the end-to-end test asserts
`manifest.createdAt <= evalReport.createdAt`.

Continuation copies `problems`, `aliases`, and `nextId`, then sets:

```json
"carriedFrom": { "arm": "<source run>", "domain": "<source domain>", "into": "<target run>" }
```

Source attempts keep their provenance. Target attempts record the target domain.

Two fields the paper does not define are pinned in `docs/09-sim-ledger-and-crsi.md`:

- `sample` = candidate index within the round (`0..k-1`);
- `backfilled` = carried from a source run and re-evaluated on the target without
  being re-proposed.

## Following the paper

The paper is the design source for the SIM layer, not a benchmark to be cloned.
"Copying the paper" here means porting its mechanisms and preserving its
semantics; it does not mean reproducing its experiments, scores, or prose.

**Paper:** *Self-Improvement Memory Enables Continual Recursive Self-Improvement*,
Xin Yu, Fei Xia, Jiaqi Pan, Youbao Tang, Chengzhi Liu, Adams Yu, Sicong Jiang,
Yanfei Chen, Lingzhou Xue, Ting Yu. arXiv:2611.18856v1, 13 Nov 2026.

### Implemented faithfully

| Paper | Here |
|---|---|
| §3.1 harness RSI: propose `C_t`, evaluate, select `H_{t+1}` | `harness-sim::round::run_round`, `harness-sim::selector` |
| §3.2 SIM entry `m_i = (c_i, [(a_ij, o_ij, p_ij)])` | `schema/v1/harness/sim-record.schema.json`, `harness_schema::SimRecord` |
| §3.2 only the chosen candidate is recorded, including regressions | `run_round` appends only `selected` |
| §3.2 identical root-cause text is merged without dropping history | `merge_policy` (trimmed comparison) |
| §3.2 predictions are recorded before evaluation and checked after | `edit-manifest.json` before evaluate; `prediction_check` |
| §3.3 continuation carries harness + SIM across benchmark/model change | `continue_run`, `carriedFrom` |
| App. D.1 entry matching | trimmed name, aliases for minted colliding ids |
| App. D.2 rules 1–8 for proposer/selector | `prompts/proposer.md`, verbatim rules |
| App. D.3 record shape | `sim-record.schema.json` + `harness_sim` |
| App. F case P5 (premature completion, missed predictions) | `fixtures/v1/valid/sim-record.json` |

The Appendix D.2 rules are reproduced verbatim in `prompts/proposer.md`:

> 1. Treat entries as prior experience, with flexibility to choose a different edit.
> 2. Check the domain, benchmark, and model behind each entry.
> 3. Start with an existing diagnosis when it explains the current failure.
> 4. Reuse the rationale and reassess the edit after a benchmark or model change.
> 5. Revise, replace, or override a harness modification when new evidence warrants it.
> 6. Revisit a tested direction only when new evidence justifies it.
> 7. Create a new problem entry when existing diagnoses do not explain the failure.
> 8. Give task-specific evidence more weight in similar settings and less when both benchmark and model change.

### Deliberately not copied

- **Hosted benchmarks.** Terminal-Bench 2.1/4, Harvey LAB, JobBench, GDPval,
  APEX-Agents, EngDesign, Frontier-Eng are not integrated. The local scripted
  suite is the only automated proof, and it is not a substitute.
- **The paper's experimental matrix.** Four domains, six cross-dataset and four
  cross-model settings, five rollouts per task, ten paired coding runs, and the
  reported scores are not reproduced.
- **Cold Start / Harness Transfer / Problem-Only Memory ablations.** The ledger
  can represent all four conditions, but the experiment harness is absent.
- **Model weights or policy training.** The policy stays fixed; this repo is the
  harness optimizer side only.
- **Dollar pricing and provider-specific cost accounting.** Not wired.
- **The paper's full proposer/selector system prompts beyond App. D.2.** The
  rules are verbatim; the surrounding operational contract is ours.
- **The paper's `sample` string labels (`"s1"`, `"s2"`).** Our schema stores the
  candidate index as an integer; the mapping is documented above.

### Additions that are ours, not the paper's

- HMP (`hmp/1.0`) as the tool wire protocol.
- JSON Schema 2020-12 boundary objects and the fail-closed validator.
- `edit-manifest.json`: the paper requires predictions before evaluation; the
  manifest is our durable, fsynced embodiment of that requirement.
- Extra eval check kinds (`toolError`, `guardDenial`, `approvalsRequired`) and
  the scripted eval suite.
- The inspector UI and daemon routes.
- `/api` and CLI surfaces, exit codes, state layout.

## Verification

```bash
cargo run -p xtask -- all              # 7 stages
cargo test --workspace                 # all unit/integration tests
cargo build --release -p harness-cli
./target/release/sim_harn eval --split evolve
```

The negative schema check was run by adding an extra field to a valid fixture:
`xtask schema` failed and named `additionalProperties` at `/extra`; the fixture
was reverted. Regressions are caught by that test, not by inspection.

Sandbox tests never claim isolation they do not have. If `bwrap` cannot create
namespaces, `filesystem_isolated` is false, sandbox-required tools refuse with
`-32006`, and isolation tests report skipped rather than passed.

## Offline dependencies

`Cargo.lock` is pinned to cached versions. For another machine with no network:

```bash
./tools/unpack-deps.sh dist/sim_harn-cargo-cache.tar.gz
cargo build --offline
```

`tools/pack-deps.sh` rebuilds the bundle from the local cargo cache. The bundle
is 11 MB / 107 `.crate` archives; it is not committed.

## Repository map

```text
crates/            one crate per layer (16 including xtask)
schema/v1/         JSON Schema 2020-12 boundary objects
fixtures/v1/       valid and per-keyword invalid fixtures
evals/             cases/, splits/{evolve,heldout}.json
prompts/           proposer.md (App. D.2 verbatim)
ui/                index.html, app.js, style.css, icon.svg
docs/              00 architecture, 09 SIM, 11 build/verification, 12 SIM audit, 13 model portability
tools/             pack-deps.sh, unpack-deps.sh
xtask via crates/xtask   narrated stages
```

## Known limits

- Chat runs are synchronous inside the loop. The web UI streams steps and can
  cancel between tool calls; the native window shows the final report and can
  cancel between tool calls. Token-by-token streaming is not implemented.
  It edits the repository you start it in. A daemon restart does not resume an
  interrupted turn; it preserves the record and asks you to rerun.
- Per-turn token counts and an approximate list-price cost are shown; a hard
  dollar quota and session-wide spend ledger are not enforced yet.
- The session SIM is a work ledger in the SIM shape (domain `interactive`), not
  the paper's harness-editing evidence. Harness rounds are the paper path.
- `sim_harn eval` is scripted unless `--policy model` is given; model eval and
  `sim_harn improve` run every case through the provider, which is slower and
  costs tokens. `provider test` and chat are the manual provider checks.
- A real provider was exercised on this host for chat and `improve` (model
  eval and proposer); no hosted benchmark was run, so the reported scores are
  local-suite scores only. The model-quality smoke suite is currently four
  coding cases, not a claim of superiority over another harness.
- Command approval grants match a token-boundary prefix and reject shell
  composition after the grant (`git push` does not approve `git push; rm`).
  A whole-tool grant such as `shell` is intentionally broader.
- The daemon binds loopback and requires a per-process POST token, but that is
  CSRF protection, not user authentication. Any local process that can reach the
  port can fetch the token; do not expose it on a network interface.
- The tool guard is a policy layer, not an OS sandbox. It runs before tools and
  again inside `tool-serve`; the shell sandbox still depends on bubblewrap
  capabilities, and `Restricted` means exactly that.
- Chat session JSON, trace records, and the run report are scrubbed with
  built-in credential patterns and the bundle's redaction patterns before they
  are written. Raw tool output copied elsewhere by another consumer may still
  contain secrets; redaction also covers model context and arguments.
- MCP support is stdio tools only: `.sim_harn/mcp.json` is read on every chat
  turn, MCP tools require an explicit grant, and resources/prompts/sampling are
  not implemented yet.
- The native desktop was visually checked on this host; Ubuntu, Fedora,
  Arch/CachyOS support is a packaging claim (GTK3 headers, XDG paths), not a
  tested distro matrix.
- `sim_harn run --split` records the intended split in the manifest; only `eval`
  and `improve` execute a split.
- `sim continue` copies the ledger and records the target manifest; the first
  target round is a separate call to `harness_sim::run_round` (there is no
  `sim round` CLI subcommand yet), as in the paper's target RSI.
- The root `index.html` is unrelated scratch and is left untouched.
