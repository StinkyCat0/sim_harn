# Contributing

## Local setup

Clone the repository and let `rust-toolchain.toml` install the stable
toolchain with `clippy` and `rustfmt`:

```bash
git clone https://github.com/StinkyCat0/sim_harn
cd sim_harn
rustup show          # confirms the active toolchain
cargo build --release -p harness-cli -p harness-desktop
```

The native desktop links GTK3, so install the development headers first
(`libgtk-3-dev` on Debian/Ubuntu, `gtk3-devel` on Fedora, `gtk3` on Arch).

## Gates

Run the same gates CI runs before opening a pull request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p xtask -- all
```

`cargo run -p xtask -- all` runs the full stage table (fmt, check, schema,
protocol, units, e2e, build). A green run is the evidence that the layers
type-check, agree with their schemas, honor the wire contracts, compose end to
end, and link the release binary.

## Branch and pull-request flow

- Branch from `main`; keep changes small and scoped to one concern.
- CI must be green before a pull request is merged.
- Do not push directly to `main`; open a pull request instead.

## What not to run in CI

- `sim-lab` model evaluations call hosted providers and cost tokens; run them
  locally and deliberately, never on a CI trigger.
- `sim_harn improve` is a manual, model-backed workflow. Do not wire it into
  CI.

## Schema and fixtures

`schema/v1/` is the source of truth for every boundary object. Changing a
schema, a fixture under `fixtures/v1/`, or an eval case requires updating the
other two and making the conformance test pass:

```bash
cargo test -p harness-schema --test conformance
```

## CLI exit codes

| Code | Meaning |
|---|---|
| `0` | ok |
| `2` | usage |
| `3` | run failed |
| `4` | guard denied |
| `5` | approval required |

`run` returns `4` or `5` when the run completed but recorded a denial or an
approval-required step, so scripts can branch without parsing output.
