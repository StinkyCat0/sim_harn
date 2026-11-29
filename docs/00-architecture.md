# Architecture

The harness is a stack of layers with one direction of knowledge: a higher
layer may read a lower layer's public types, never its internals, and a lower
layer must not know that the layer above exists. Every boundary object has a
JSON Schema in `schema/v1/`; every Rust type that crosses a boundary mirrors it
with `deny_unknown_fields`, so the schema and the type fail together.

```mermaid
graph TD
  schema[harness-schema<br/>ids, DTOs, validator]
  protocol[harness-protocol<br/>HMP server + client]
  core[harness-core<br/>event log, config, clock, paths]
  context[harness-context<br/>context plan]
  sandbox[harness-sandbox<br/>bwrap, rlimits, snapshots]
  tools[harness-tools<br/>catalog, fs/search/shell, dispatch]
  guard[harness-guard<br/>policy, approvals, redaction]
  provider[harness-provider<br/>model wires]
  loop[harness-loop<br/>policy, steps, budget, trace]
  eval[harness-eval<br/>cases, checks, splits]
  artifact[harness-artifact<br/>bundle, digest, edits]
  sim[harness-sim<br/>ledger, proposer, rounds]
  cli[harness-cli<br/>sim_harn]
  daemon[harness-daemon<br/>API + web UI + chat jobs]
  desktop[harness-desktop<br/>native GTK3 shell]
  xtask[xtask<br/>stages]

  schema --> protocol
  schema --> core
  schema --> context
  schema --> tools
  schema --> guard
  schema --> eval
  schema --> artifact
  schema --> sim
  core --> context
  context --> loop
  sandbox --> tools
  tools --> loop
  guard --> loop
  tools --> eval
  loop --> eval
  schema --> provider
  loop --> provider
  artifact --> sim
  eval --> sim
  loop --> cli
  schema --> daemon
  guard --> daemon
  tools --> daemon
  loop --> daemon
  sim --> daemon
  eval --> daemon
  protocol --> cli
  daemon --> cli
  daemon --> desktop
```

## Crates

**`harness-schema`** owns the identifiers, the serde types that mirror
`schema/v1`, the embedded schema table, and the single JSON-Schema validator.
It must never know about files, processes, or the network: it is pure data plus
validation, which is what lets every other crate agree on the same objects.

**`harness-protocol`** owns HMP framing: JSON-RPC 2.0 lines, the method and
error-code constants, the `_meta.harness` extension, the stdio transport, the
server dispatch loop, and the child-process client. It must never own tool
semantics: it routes a name and arguments and reports what the provider said.

**`harness-core`** owns the append-only event log, the run config, the clock,
and the state-root layout under `.sim_harn/`. It must never assemble a prompt or
decide a policy: it records what happened, not what should happen.

**`harness-context`** owns the context plan: segments, priority, fate, token
estimation, budget arithmetic, compaction proposals, and the prompt digest. It
must never mutate the log; a compaction is an event the runtime appends.

**`harness-sandbox`** owns process isolation: backend detection, the bubblewrap
command line, rlimits, wall-clock kills, workspace snapshots, and the sandboxed
tool-server launcher. It must never decide whether a tool may run; that is the
guard's call, and it must report honestly when isolation is unavailable.

**`harness-tools`** owns the built-in catalog (including glob/grep), JSON-Schema
argument validation, the fs/edit/search/shell handlers, and the `ToolProvider`
implementation that makes built-ins and external HMP servers interchangeable.
It must never bypass the guard or the sandbox: the dispatcher is the only entry
point.

**`harness-guard`** owns the side-effect policy, the append-only approval
ledger, the verdict type, and credential redaction. It must never execute a
tool or edit a workspace file: it answers allow, require-approval, or deny with
a rule name.

**`harness-provider`** owns provider configuration (0600 file), presets, the
OpenAI/Anthropic/Gemini wire bodies, the blocking HTTP transport, and retry
arithmetic. It must never loop, trace, or touch tools: it turns a prompt into a
`ModelReply`.

**`harness-loop`** owns the loop: the `Policy` seam, step records, turn/tool/
token budgets, stall detection, guard interception, tool dispatch, verification,
delegation, trace writing, and the run report. It must never invent provider
semantics or tool behavior; it sequences the layers and records each decision.

**`harness-eval`** owns cases with hidden checks, workspace fixtures, the case
runner, split loading, score aggregation, and report I/O. It must never see a
case's checks from the model's side: the task text is the only visible part.

**`harness-artifact`** owns a harness bundle's on-disk layout, the canonical
bundle digest, the editable surface, and edit application with path rejection.
It must never run anything: it produces a directory and a `sha256:` value.

**`harness-sim`** owns the SIM ledger, the name-merge/alias policy, prediction
accounting, the proposer and selector seams, round ordering
(manifest-before-eval), and cross-run continuation. It must never evaluate a
candidate before its edit manifest exists on disk.

**`harness-daemon`** owns the local HTTP API, the embedded inspector UI, chat
jobs (start/poll/cancel/persisted recovery), the per-process POST token,
cross-process session/daemon locks, session grants and undo snapshots, and the
browser fallback. It must never hold harness state that cannot be reconstructed
from `.sim_harn/`; it is a view over the files the CLI writes.

**`harness-desktop`** owns the native GTK3 window: four tabs over the same
crates, worker threads for blocking turns, and cancellation through
`ChatOptions.cancel`. It must never fork the loop or the tool layer; it is a
second shell over the public APIs, not a second implementation.

**`harness-cli`** owns argument parsing, exit codes, and the wiring of the
layers into commands. It must never contain a second copy of a layer's logic.

**`xtask`** owns the narrated build: the stage table, numbering, timing, and
failure excerpts. It must never be a dependency of a shipped crate.
