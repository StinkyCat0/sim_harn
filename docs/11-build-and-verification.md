# Build and verification

`cargo run -p xtask -- all` runs seven stages in a load-bearing order. Each
banner names what a green run proves; a failure prints the exit code, the exact
command, and the last 40 lines of combined output.

```text
[1/7] fmt — formatting is canonical so diffs are reviewable
[2/7] check — every crate type-checks
[3/7] schema — every schema and fixture agrees
[4/7] protocol — the wire protocol holds its contracts
[5/7] units — layer invariants
[6/7] e2e — the layers compose
[7/7] build — the shipped binary links
```

## Why this order

1. **fmt** first: a formatting diff hides a semantic one, and a formatter
   failure is cheap to fix before anything compiles.
2. **check** before tests: a type error is not a test failure, and
   `--all-targets` includes test code so a broken test signature surfaces here.
3. **schema** before protocol and units: every layer's DTO is pinned to a
   schema fixture. If a schema and its Rust type disagree, every later test
   would be measuring the wrong object.
4. **protocol** before units: HMP is the seam between the harness and any
   external tool process; its contract failures are not layer bugs.
5. **units** before e2e: cheap invariant tests localize a break that the
   end-to-end test would only report as a wrong score.
6. **e2e** before build: composition is the actual product claim, and a debug
   test binary is far cheaper than a release build.
7. **build** last: the only stage that proves the shipped artifact links with
   the release profile.

A single stage can be run by name (`cargo run -p xtask -- schema`); the number
in the banner is always the stage's position in the full table, so `[3/7]`
identifies the same proof whether you ran one stage or all of them.

## What a green run proves, and what it does not

- Green means: the tree formats, type-checks across all targets, agrees with
  its schemas on the fixtures, honors the protocol contracts, passes layer
  invariants, composes end to end, and links a release binary.
- Green does not mean: a real model produced a good answer, a hosted benchmark
  passed, or the sandbox isolated anything. Those are checked separately:
  model calls are manual (`sim_harn provider test`), and sandbox tests report
  *skipped* when `bwrap` cannot create namespaces — never *passed*.
- All automated proof uses `ScriptedPolicy`. No network, no API key, no clock
  dependence.

## Fetching dependencies on a fresh clone

`.cargo/config.toml` sets `[net] offline = true`, so cargo never touches the
network on its own. On a machine whose cargo cache lacks the pinned crates, the
first build fails with `no matching package named ... found`. Populate the
cache once, by either route:

```bash
# with network: download exactly what Cargo.lock pins
cargo fetch --locked --config net.offline=false

# without network: unpack a bundle made by tools/pack-deps.sh on another machine
sha256sum -c dist/sim_harn-cargo-cache.tar.gz.sha256
tools/unpack-deps.sh dist/sim_harn-cargo-cache.tar.gz
```

Every later build, test, and `xtask` run stays offline.

## Sandbox prerequisite on Ubuntu 23.10+

Ubuntu sets `kernel.apparmor_restrict_unprivileged_userns=1`, which stops
`bwrap` from creating namespaces unless an AppArmor profile allows it. The
symptom is `bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted`,
and `cargo run -p xtask -- all` fails at `[5/7] units` with
`scripted_evolve_split_scores_eight_of_eight` scoring 5 instead of 8.

Fix it once per machine:

```bash
tools/setup-bwrap-apparmor.sh              # installs and loads the profile; sudo prompts
tools/setup-bwrap-apparmor.sh --uninstall  # reverts it
```

The script installs AppArmor's upstream `bwrap-userns-restrict` profile,
vendored at `tools/apparmor/` and pinned by SHA-256 to upstream commit
`1979af77`. It allows user namespaces for `/usr/bin/bwrap` only and strips
capabilities from everything `bwrap` launches, so the system-wide restriction
stays on for every other program. It does nothing if `bwrap` already works,
and it refuses to overwrite or conflict with an existing `bwrap` profile.
Do not disable the sysctl as a workaround: that turns off the restriction for
every program on the machine.

## Native desktop build

`harness-desktop` is a GTK3 window written against the C ABI; it has no Rust
GUI crate dependency and no HTTP hop. Build both shipped binaries:

```bash
# Ubuntu / Debian
sudo apt install libgtk-3-dev bubblewrap
# Fedora
sudo dnf install gtk3-devel bubblewrap
# Arch / CachyOS
sudo pacman -S --needed gtk3 bubblewrap base-devel

cargo build --release -p harness-cli -p harness-desktop
./target/release/sim_harn desktop            # native window
./target/release/sim_harn desktop --browser  # embedded web UI fallback
```

`./install.sh` installs both binaries, the icon, and a `.desktop` entry whose
`Exec` is `sim_harn-desktop`. The native window needs an X11 or Wayland display;
headless hosts should use `sim_harn serve` or the CLI. The web daemon requires
`X-Sim-Harn-Token` on every POST; the UI fetches it from `/api/token`, and a
curl example is in the README.
