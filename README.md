# sim_harn

A coding-agent harness in Rust: context assembly, tool interface, sandboxed
execution, control loop, guardrails, and deterministic evals — with a local
inspector for every layer.

**Status: the machinery is real; no model provider is wired yet.** Runs are
driven by scripted policies, so the loop, guards, and evals are exercised, but
the agent does not yet reason. See `docs/` for screenshots.

## Install (from a clone)

```sh
git clone https://github.com/StinkyCat0/sim_harn.git
cd sim_harn
./install.sh
```

Then press **Super**, type `sim_harn`, Enter — or run `sim_harn desktop`.

`install.sh` builds the current checkout in release mode and installs the
binary, icon, and launcher entry under `~/.local`. Re-run it after pulling to
rebuild from the new commit. `./install.sh --uninstall` removes them.

## Run from source

```sh
cargo run -p harness-daemon -- desktop   # app window
cargo run -p harness-daemon -- serve     # http://127.0.0.1:7411
```

Desktop mode prefers a Chromium-family browser in `--app` mode with a private
profile (`~/.local/share/sim_harn/profile`); without one it opens the default
browser and keeps serving until Ctrl+C. `SIM_HARN_BROWSER` overrides the
command, `SIM_HARN_PORT` the serve port.

## Tests

```sh
cargo test
```

77 tests across context, tools, sandbox, loop, guards, and eval.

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
