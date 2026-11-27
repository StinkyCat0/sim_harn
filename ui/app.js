const $ = (id) => document.getElementById(id);

const RAIL = {
  system: "#8b93ff",
  rules: "#f4b942",
  task: "#56d4c6",
  memo: "#c39cf5",
  scratchpad: "#6fdba0",
  user: "#6cb2f8",
  assistant: "#b9c6d4",
  tool_call: "#93a1b2",
  tool_result: "#f0a06a",
  summary: "#56d4c6",
};
const ROLE = {
  user: "#6cb2f8",
  assistant: "#b9c6d4",
  tool_call: "#93a1b2",
  tool_result: "#f0a06a",
  scratchpad: "#6fdba0",
  memo: "#c39cf5",
  compact: "#56d4c6",
};

const S = { data: null, tab: "plan", open: new Set(), sliderInit: false, hideExcluded: false, sandbox: null, loop: null, eval: null, traces: [], provider: null, logCollapsed: false, session: null, running: false, runId: null };
let patchTimer = null;
let reqSeq = 0;

const esc = (s) =>
  String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const fmt = (n) => Number(n || 0).toLocaleString("en-US");
const pct = (a, b) => (b ? Math.round((a / b) * 100) : 0);
const clamp = (s, n) => (s.length > n ? s.slice(0, n - 1) + "…" : s);
const firstLine = (s) => clamp(String(s).split("\n")[0].replace(/\s+/g, " ").trim(), 96);
const live = (s) => s.fate.status === "included" || s.fate.status === "truncated";

async function api(path, opts = {}) {
  const res = await fetch(path, { headers: { "content-type": "application/json" }, ...opts });
  if (!res.ok) throw new Error(`${res.status} ${await res.text()}`);
  return res.json();
}

/// Only the newest request may paint. A slow earlier response would otherwise
/// overwrite a fresher plan (slider drags, fast clicks).
async function applyFrom(pending) {
  const id = ++reqSeq;
  const data = await pending;
  if (id !== reqSeq) return;
  S.data = data;
  render();
}

async function mutate(path, body) {
  try {
    await applyFrom(api(path, { method: "POST", body: JSON.stringify(body ?? {}) }));
  } catch (err) {
    console.error(err);
  }
}

/* ---------- render ---------- */

function render() {
  const d = S.data;
  if (!d) return;
  const { config, plan, events } = d;

  $("model").textContent = config.model;
  $("foot-host").textContent = location.host;
  const ratio = plan.budget ? plan.used / plan.budget : 0;
  $("fill").style.width = Math.min(100, ratio * 100) + "%";
  $("fill").className = "fill" + (plan.overBudget ? " bad" : ratio > 0.9 ? " warn" : "");
  $("reserve").style.width = plan.budget ? (plan.reserve / plan.budget) * 100 + "%" : "0";
  $("budget-label").innerHTML = `<b>${fmt(plan.used)}</b><span class="dim"> / ${fmt(plan.effective)}</span>`;
  $("meter-pct").textContent = pct(plan.used, plan.effective) + "%" + (plan.overBudget ? " over" : "");
  $("fp").textContent = plan.fingerprint.slice(0, 8);
  $("fp").title = "prompt fingerprint " + plan.fingerprint;

  renderComposition(plan);
  $("ev-meta").textContent = `${events.length} logged`;
  $("events").innerHTML = renderEvents(events, plan, config);
  $("notice").classList.toggle("hidden", !plan.overBudget);
  if (plan.overBudget) {
    $("notice").textContent = `over budget by ${fmt(plan.used - plan.effective)} tokens — pinned and recent content alone exceeds the window`;
  }

  $("plan-meta").innerHTML = renderPlanMeta(plan);
  $("segments").innerHTML = renderSegments(plan);
  $("prompt").textContent = plan.prompt;
  $("diff").innerHTML = renderDiff(plan, d.previous || null);
  if (!S.toolsRendered) {
    renderTools(d);
    S.toolsRendered = true;
  }

  for (const t of document.querySelectorAll(".tab")) t.classList.toggle("on", t.dataset.tab === S.tab);
  $("pane-plan").classList.toggle("hidden", S.tab !== "plan");
  $("pane-prompt").classList.toggle("hidden", S.tab !== "prompt");
  $("pane-diff").classList.toggle("hidden", S.tab !== "diff");
  $("pane-tools").classList.toggle("hidden", S.tab !== "tools");
  $("pane-sandbox").classList.toggle("hidden", S.tab !== "sandbox");
  $("pane-loop").classList.toggle("hidden", S.tab !== "loop");
  $("pane-eval").classList.toggle("hidden", S.tab !== "eval");
  $("copy").textContent = S.tab === "prompt" ? "copy" : "copy prompt";

  const compactions = events.filter((e) => e.event.type === "compact").length;
  $("foot-stats").textContent = `${plan.stats.events} events · ${compactions} recorded compactions · ${plan.compileUs} µs`;

  if (!S.sliderInit) {
    $("budget").value = config.budgetTokens;
    $("toolcap").value = config.maxToolTokens;
    S.sliderInit = true;
  }
  $("budget-out").textContent = fmt(config.budgetTokens);
  $("toolcap-out").textContent = fmt(config.maxToolTokens);
}

function renderComposition(plan) {
  const by = new Map();
  for (const s of plan.segments) {
    if (!live(s)) continue;
    by.set(s.source, (by.get(s.source) || 0) + s.tokens);
  }
  const rows = [...by.entries()].sort((a, b) => b[1] - a[1]);
  const total = rows.reduce((n, [, t]) => n + t, 0) || 1;
  const color = (src) => RAIL[src] || "#6b7a8d";
  $("comp-bar").innerHTML = rows
    .map(
      ([src, t]) =>
        `<i style="width:${(t / total) * 100}%;background:${color(src)}" title="${src.replace(/_/g, " ")} · ${fmt(t)} tokens"></i>`
    )
    .join("");
  $("comp-legend").innerHTML = rows
    .map(
      ([src, t]) =>
        `<span style="color:${color(src)}"><i class="swatch"></i>${esc(src.replace(/_/g, " "))} <b>${fmt(t)}</b> <span class="dim">${pct(t, total)}%</span></span>`
    )
    .join("");
}

function renderPlanMeta(plan) {
  const st = plan.stats;
  const excluded = plan.segments.length - st.included;
  return [
    `<b>${st.included}</b> in prompt`,
    `<span class="sep">·</span>`,
    `<span>${st.compacted} compacted</span>`,
    `<span class="sep">·</span>`,
    `<span>${st.dropped} dropped</span>`,
    `<span class="sep">·</span>`,
    `<span>${st.truncated} cut</span>`,
    `<span class="grow"></span>`,
    `<button class="btn ghost small" data-toggle="excluded">${S.hideExcluded ? "show" : "hide"} ${excluded} excluded</button>`,
  ].join("");
}

function renderEvents(events, plan, config) {
  const bySeq = new Map(plan.segments.filter((s) => s.seq != null).map((s) => [s.seq, s]));
  const pins = new Set(config.pins || []);
  return events
    .map((e) => {
      const type = e.event.type;
      const text = e.event.text ?? e.event.input ?? e.event.summary ?? "";
      const seg = bySeq.get(e.seq);
      const key = "ev" + e.seq;
      const open = S.open.has(key);
      const pinned = pins.has(e.seq);
      const name = type === "compact" ? `${(e.event.covers || []).length} steps` : e.event.name || "";
      const dot = stateDot(seg, type);
      const tok = seg ? fmt(seg.tokens) : "";
      return `<li class="event" style="--role:${ROLE[type] || "var(--line2)"}">
        <div class="ev-head">
          <span class="badge b-${type}">${esc(type.replace("_", " "))}</span>
          <span class="ev-name">${esc(name)}</span>
          <span class="grow"></span>
          <span class="num dim">${tok}</span>
          ${dot}
          <button class="pin ${pinned ? "on" : ""}" data-pin="${e.seq}" title="${pinned ? "unpin" : "pin"} this step in context" aria-label="pin event ${e.seq}">${pinned ? "●" : "○"}</button>
          <span class="num dim">#${e.seq}</span>
        </div>
        <div class="ev-body ${open ? "" : "clamp"}">${esc(text)}</div>
        <button class="expand" data-expand="${key}">${open ? "collapse" : "expand"}</button>
      </li>`;
    })
    .join("");
}

/// One glyph of state per event: where this step ended up in the plan.
function stateDot(seg, type) {
  if (!seg) {
    return type === "compact"
      ? `<span class="dotstate s-summed" title="recorded compaction"></span>`
      : "";
  }
  switch (seg.fate.status) {
    case "dropped":
      return `<span class="dotstate s-dropped" title="dropped: ${esc(seg.fate.reason)}"></span>`;
    case "summarized":
      return `<span class="dotstate s-summed" title="replaced by ${esc(seg.fate.into)}"></span>`;
    case "truncated":
      return `<span class="dotstate s-cut" title="truncated from ${fmt(seg.originalTokens)} tokens"></span>`;
    default:
      return `<span class="dotstate s-in" title="in the prompt"></span>`;
  }
}

function renderSegments(plan) {
  const rows = S.hideExcluded ? plan.segments.filter(live) : plan.segments;
  if (!rows.length) return `<li class="diff-empty">nothing included at this budget</li>`;
  return rows
    .map((s) => {
      const on = live(s);
      const rail = RAIL[s.source] || "#6b7a8d";
      const width = on ? Math.min(100, Math.max(2, (s.tokens / plan.budget) * 100)) : 0;
      const from = s.originalTokens > s.tokens ? ` <em>← ${fmt(s.originalTokens)}</em>` : "";
      return `<li class="seg ${on ? "in" : "out"}" data-fate="${s.fate.status}" style="--rail:${rail}">
        <span class="rail"></span>
        <div>
          <div class="seg-top">
            <span class="src">${esc(s.source.replace(/_/g, " "))}</span>
            <span class="seg-label">${esc(s.label)}</span>
            <span class="grow"></span>
            <span class="pri p-${s.priority}">${s.priority}</span>
            <span class="tok" title="${pct(s.tokens, plan.used)}% of the prompt · ${fmt(s.tokens)} tokens">${fmt(s.tokens)}${from}</span>
          </div>
          <div class="bar" title="${fmt(s.tokens)} / ${fmt(plan.budget)} window tokens"><i style="width:${width}%"></i></div>
          ${fateChip(s)}
          <details><summary>${esc(firstLine(s.text))}</summary><pre>${esc(s.text)}</pre></details>
        </div>
      </li>`;
    })
    .join("");
}

function fateChip(seg) {
  const f = seg.fate;
  if (f.status === "truncated") return `<span class="fate truncated">truncated · −${fmt(f.dropped)} tokens</span>`;
  if (f.status === "dropped") return `<span class="fate dropped">dropped · ${esc(f.reason)}</span>`;
  if (f.status === "summarized") return `<span class="fate summarized">replaced by summary ${esc(f.into.replace("sum:", "").replace("-", "–"))}</span>`;
  return "";
}

function renderDiff(cur, prev) {
  if (!prev) return `<li class="diff-empty">no previous plan yet — mutate the session and the delta shows up here</li>`;
  const pm = new Map(prev.segments.filter(live).map((s) => [s.id, s]));
  const cm = new Map(cur.segments.filter(live).map((s) => [s.id, s]));
  const rows = [];
  for (const [id, s] of cm) {
    if (!pm.has(id)) rows.push({ kind: "added", s });
    else if (pm.get(id).text !== s.text) rows.push({ kind: "changed", s, before: pm.get(id) });
  }
  for (const [id, s] of pm) if (!cm.has(id)) rows.push({ kind: "removed", s });

  const sum = `<li class="sum"><span class="sig"></span><span class="kind">total</span><span>${fmt(prev.used)} → ${fmt(cur.used)} tokens · ${rows.length} change${rows.length === 1 ? "" : "s"}</span></li>`;
  if (!rows.length) {
    return sum + `<li class="diff-empty">identical content and order (config change outside the plan?)</li>`;
  }
  const sig = { added: "+", removed: "−", changed: "~" };
  return (
    sum +
    rows
      .map(
        (r) =>
          `<li class="${r.kind}"><span class="sig">${sig[r.kind]}</span><span class="kind">${r.kind}</span><span>${esc(r.s.label)}</span><span class="num dim">${esc(r.s.id)}</span><span class="grow"></span><span class="num dim">${fmt(r.s.tokens)}${r.before ? ` ← ${fmt(r.before.tokens)}` : ""}</span></li>`
      )
      .join("")
  );
}

/* ---------- layout ---------- */

function setLogCollapsed(collapsed) {
  S.logCollapsed = collapsed;
  document.querySelector("main").classList.toggle("log-collapsed", collapsed);
  try {
    localStorage.setItem("sim_harn:logCollapsed", collapsed ? "1" : "0");
  } catch {
    /* private mode */
  }
}

/* ---------- provider ---------- */

async function loadProvider() {
  try {
    const state = await api("/api/provider");
    S.provider = state;
    $("provider-state").textContent = state.configured
      ? `model: ${state.provider.kind} · ${state.provider.model}`
      : "model: not configured";
    renderPresets();
    if (state.provider) {
      $("pv-base").value = state.provider.baseUrl;
      $("pv-model").value = state.provider.model;
    }
  } catch (err) {
    console.error(err);
  }
}

function presets() {
  return (S.provider && S.provider.presets) || [];
}

function selectedPreset() {
  return presets().find((preset) => preset.id === $("pv-preset").value);
}

function renderPresets() {
  const list = presets();
  if (!list.length) return;
  $("pv-preset").innerHTML =
    list.map((preset) => `<option value="${esc(preset.id)}">${esc(preset.label)}</option>`).join("") +
    `<option value="custom">Custom (OpenAI-compatible)</option>`;
  const current = S.provider && S.provider.provider && S.provider.provider.preset;
  $("pv-preset").value = current && list.some((preset) => preset.id === current) ? current : current === "" ? "custom" : list[0].id;
}

function applyPreset() {
  const preset = selectedPreset();
  if (!preset) return;
  $("pv-base").value = preset.baseUrl;
  $("pv-model").value = preset.model;
  $("pv-status").textContent = preset.needsKey ? "key required" : "local endpoint · key optional";
}

async function saveProvider() {
  const preset = selectedPreset();
  const body = {
    preset: preset ? preset.id : "",
    kind: preset ? preset.kind : "openai",
    baseUrl: $("pv-base").value,
    model: $("pv-model").value,
    apiKey: $("pv-key").value,
  };
  if (!body.apiKey) delete body.apiKey;
  try {
    await api("/api/provider", { method: "POST", body: JSON.stringify(body) });
    $("pv-key").value = "";
    $("pv-status").textContent = "saved";
    await loadProvider();
    try {
      S.session = localStorage.getItem("sim_harn:session");
    } catch {
      S.session = null;
    }
    renderSession();
    try {
      setLogCollapsed(localStorage.getItem("sim_harn:logCollapsed") === "1");
    } catch {
      /* private mode */
    }
  } catch (err) {
    $("pv-status").textContent = String(err);
  }
}

async function testProvider() {
  $("pv-status").textContent = "testing…";
  try {
    const result = await api("/api/provider/test", { method: "POST", body: "{}" });
    $("pv-status").textContent = result.ok
      ? `ok · ${result.latencyMs} ms · ${result.text}`
      : `failed: ${result.error}`;
  } catch (err) {
    $("pv-status").textContent = String(err);
  }
}

/* ---------- eval ---------- */

async function loadEval() {
  try {
    S.eval = await api("/api/eval");
    S.traces = await api("/api/traces");
    renderEval();
  } catch (err) {
    console.error(err);
  }
}

function renderEval() {
  const state = S.eval || {};
  const last = state.last;
  if (last) {
    const prev = state.previous ? ` · prev ${Math.round(state.previous.score * 100)}%` : "";
    $("eval-summary").textContent = `${last.passed}/${last.total} · ${Math.round(last.score * 100)}% · ${last.durationMs} ms${prev}`;
    $("eval-report").innerHTML = last.cases.map(caseCard).join("");
  } else {
    $("eval-summary").textContent = "not run yet";
    $("eval-report").innerHTML = `<div class="diff-empty">no eval runs yet</div>`;
  }

  const traces = S.traces || [];
  $("trace-list").innerHTML = traces.length
    ? traces
        .map(
          (trace) =>
            `<button class="trace" data-trace="${esc(trace.id)}"><span>${esc(trace.id)}</span><span class="dim">${(trace.bytes / 1024).toFixed(1)} KB</span></button>`
        )
        .join("")
    : `<div class="diff-empty">no traces yet</div>`;
}

function caseCard(c) {
  return `<div class="case ${c.passed ? "ok" : "bad"}">
    <div class="case-head">
      <span class="chip ${c.passed ? "ok" : "warn"}"><i></i>${c.passed ? "pass" : "fail"}</span>
      <b>${esc(c.name)}</b>
      <span class="grow"></span>
      <span class="dim num">${esc(c.status)} · ${c.turns} turns · ${c.toolCalls} calls · ${c.durationMs} ms</span>
    </div>
    <ul class="checks">${c.checks
      .map(
        (check) =>
          `<li class="${check.passed ? "ok" : "bad"}"><span class="glyph">${check.passed ? "✓" : "✗"}</span><span>${esc(check.name)}</span><span class="check-detail dim">${esc(check.detail)}</span></li>`
      )
      .join("")}</ul>
  </div>`;
}

async function runEval() {
  $("eval-summary").textContent = "running…";
  try {
    await api("/api/eval/run", { method: "POST", body: "{}" });
    await loadEval();
    await loadProvider();
    try {
      S.session = localStorage.getItem("sim_harn:session");
    } catch {
      S.session = null;
    }
    renderSession();
    try {
      setLogCollapsed(localStorage.getItem("sim_harn:logCollapsed") === "1");
    } catch {
      /* private mode */
    }
  } catch (err) {
    $("eval-summary").textContent = String(err);
  }
}

async function showTrace(id) {
  const view = await api(`/api/traces/${encodeURIComponent(id)}`);
  const pre = $("trace-view");
  pre.textContent = view.text;
  pre.classList.remove("hidden");
}

/* ---------- loop ---------- */

async function loadLoop() {
  try {
    S.loop = await api("/api/loop");
    const agents = S.loop.agents.map((a) => a.name).join(", ");
    $("loop-note").textContent = `${S.loop.note} · agents: ${agents}`;
  } catch (err) {
    console.error(err);
  }
}

function renderSession() {
  $("loop-session").textContent = S.session ? `session ${S.session.slice(0, 14)}` : "session: new";
}

function resetSession() {
  S.session = null;
  try {
    localStorage.removeItem("sim_harn:session");
  } catch {
    /* private mode */
  }
  renderSession();
}

async function runLoop() {
  if (S.running) return;
  S.running = true;
  S.runId = (crypto.randomUUID ? crypto.randomUUID() : `${Date.now()}`);
  const startedAt = Date.now();
  $("loop-cancel").classList.remove("hidden");
  $("loop-report").innerHTML = `<div class="diff-empty">running…</div>`;
  const timer = setInterval(() => {
    $("loop-elapsed").textContent = `${Math.floor((Date.now() - startedAt) / 1000)}s`;
  }, 500);
  const body = {
    task: $("loop-task").value,
    policy: $("loop-model").checked ? "model" : "scripted",
    session: S.session || undefined,
    runId: S.runId,
    maxTurns: Number($("loop-turns").value),
    maxTotalTokens: Number($("loop-tokens").value),
    stallAfter: Number($("loop-stall").value),
    verify: $("loop-verify").checked,
    approved: $("loop-approve").value
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean),
  };
  try {
    const report = await api("/api/run", { method: "POST", body: JSON.stringify(body) });
    if (report.session) {
      S.session = report.session;
      try {
        localStorage.setItem("sim_harn:session", S.session);
      } catch {
        /* private mode */
      }
      renderSession();
    }
    renderRun(report);
  } catch (err) {
    $("loop-report").innerHTML = `<div class="diff-empty">${esc(String(err))}</div>`;
  } finally {
    S.running = false;
    S.runId = null;
    clearInterval(timer);
    $("loop-elapsed").textContent = "";
    $("loop-cancel").classList.add("hidden");
  }
}

async function cancelRun() {
  if (!S.runId) return;
  $("loop-elapsed").textContent = "cancelling…";
  try {
    await api("/api/run/cancel", { method: "POST", body: JSON.stringify({ id: S.runId }) });
  } catch (err) {
    console.error(err);
  }
}

function renderRun(report) {
  const ok = report.status === "completed";
  const head = `<div class="run-head">
    <span class="chip ${ok ? "ok" : "warn"}"><i></i>${esc(report.status)}</span>
    <span class="run-reason">${esc(report.reason)}</span>
    ${report.blocked ? `<span class="chip warn"><i></i>${report.blocked} blocked</span>` : ""}
    ${report.redactions ? `<span class="chip warn"><i></i>${report.redactions} redacted</span>` : ""}
    <span class="grow"></span>
    <span class="dim num">${report.turns} turns · ${report.toolCalls} calls · ${fmt(report.tokens)} ctx · ${fmt(report.totalTokens)} est · ${report.durationMs} ms</span>
  </div>`;
  const kids = report.children.map(subRun).join("");
  const steps = `<ol class="run-steps">${report.steps.map(stepRow).join("")}</ol>`;
  const final = report.finalText
    ? `<div class="run-final"><span class="dim">final</span> ${esc(report.finalText)}</div>`
    : "";
  $("loop-report").innerHTML =
    head + (kids ? `<div class="run-kids">${kids}</div>` : "") + steps + final;
}

function stepRow(step) {
  const glyph = { tool: "⚙", delegate: "⇢", assistant: "·", finish: "■", guard: "⊘", verify: "✓" }[step.kind] || "·";
  return `<li class="run-step ${step.ok ? "" : "bad"}">
    <span class="glyph">${glyph}</span>
    <span class="num dim">${step.turn}</span>
    <span class="step-label">${esc(step.label)}</span>
    ${step.durationMs ? `<span class="num dim">${step.durationMs} ms</span>` : `<span></span>`}
    <details><summary>${esc(firstLine(step.detail))}</summary><pre>${esc(step.detail)}</pre></details>
  </li>`;
}

function subRun(child) {
  return `<div class="subrun">
    <div class="subrun-head"><span class="chip">${esc(child.agent)}</span><span class="dim num">${esc(child.status)}</span><span class="grow"></span><span class="dim num">${child.turns} turns · ${child.toolCalls} calls · ${child.durationMs} ms</span></div>
    <div class="subrun-task">${esc(child.task)}</div>
    <ol class="run-steps">${child.steps.map(stepRow).join("")}</ol>
  </div>`;
}

/* ---------- sandbox ---------- */

async function loadSandbox() {
  try {
    S.sandbox = await api("/api/sandbox");
    renderSandbox();
  } catch (err) {
    console.error(err);
  }
}

function renderSandbox() {
  const view = S.sandbox;
  if (!view) return;
  const c = view.capabilities;
  const chip = (ok, label) => `<span class="chip ${ok ? "ok" : "warn"}"><i></i>${esc(label)}</span>`;
  const usedMb = (view.usageBytes / 1048576).toFixed(1);
  const pct = Math.min(100, (view.usageBytes / (c.limits.maxWorkspaceMb * 1048576)) * 100);
  $("sb-caps").innerHTML = [
    `<span class="chip">${esc(c.backend)}${c.version ? " · " + esc(c.version.replace(/^[^0-9]*/, "")) : ""}</span>`,
    chip(c.filesystemIsolated, "fs"),
    chip(c.networkIsolated, c.networkAllowed ? "net on" : "net off"),
    chip(c.pidIsolated, "pid"),
    chip(c.userIsolated, "user"),
    `<span class="dim">cpu ${c.limits.cpuSeconds}s · mem ${c.limits.memoryMb} MB · file ${c.limits.maxFileMb} MB · tmp ${c.limits.tmpMb} MB</span>`,
    `<span class="grow"></span>`,
    `<span class="sb-usage"><span class="usage-bar"><i style="width:${pct}%"></i></span><b>${usedMb}</b> / ${c.limits.maxWorkspaceMb} MB</span>`,
    `<span class="dim">${esc(c.workspace)}</span>`,
  ].join("");
  $("sb-snaps").innerHTML = view.snapshots.length
    ? view.snapshots.map(snapRow).join("")
    : `<div class="diff-empty">no snapshots yet</div>`;
}

function snapRow(snap) {
  const when = new Date(snap.createdAt).toLocaleString("en-GB", { hour12: false });
  return `<div class="snap">
    <div class="snap-main"><b>${esc(snap.label)}</b><span class="dim num">${esc(snap.id.slice(0, 14))}</span></div>
    <div class="snap-meta num dim">${fmt(snap.files)} files · ${(snap.bytes / 1024).toFixed(0)} KB · ${esc(when)}</div>
    <div class="snap-actions">
      <button class="btn ghost small" data-sb-restore="${esc(snap.id)}">restore</button>
      <button class="btn ghost small" data-sb-drop="${esc(snap.id)}">drop</button>
    </div>
  </div>`;
}

async function sbRun() {
  const command = $("sb-cmd").value;
  if (!command.trim()) return;
  $("sb-exec-summary").textContent = "running…";
  try {
    const exec = await api("/api/sandbox/exec", { method: "POST", body: JSON.stringify({ command }) });
    const status = exec.error ? "error" : exec.exit === 0 ? "ok" : `exit ${exec.exit ?? "signal"}`;
    $("sb-exec-summary").textContent = `${status} · ${exec.durationMs} ms · ${exec.backend}`;
    const body = exec.error
      ? exec.error
      : [exec.stdout, exec.stderr].filter(Boolean).join("\n") || "(no output)";
    $("sb-exec-out").innerHTML = `<div class="outcome ${exec.exit === 0 && !exec.error ? "good" : "bad"}">
      <div class="oc-head"><b>${exec.error ? "sandbox" : "exit " + (exec.exit ?? "signal")}</b><span class="st">${exec.error ? "failed" : exec.exit === 0 ? "ok" : "non-zero"}</span><span class="grow"></span><span class="dim">${exec.durationMs} ms · ${esc(exec.backend)}</span></div>
      <pre>${esc(body)}</pre></div>`;
    loadSandbox();
  } catch (err) {
    $("sb-exec-summary").textContent = String(err);
  }
}

async function sbSnapshot() {
  const label = $("sb-label").value.trim() || "checkpoint";
  await api("/api/sandbox/snapshot", { method: "POST", body: JSON.stringify({ label }) });
  await loadSandbox();
}

async function sbCleanup() {
  await api("/api/sandbox/cleanup", { method: "POST", body: "{}" });
  await loadSandbox();
}

/* ---------- tools ---------- */

function renderTools(d) {
  $("workspace").textContent = d.workspace;
  $("tool-count").textContent = `${d.tools.length} tools`;
  $("catalog").innerHTML = d.tools.map(toolCard).join("");
}

function toolCard(tool, index) {
  const rows = tool.params
    .map(
      (p) =>
        `<tr><td><code>${esc(p.name)}</code></td><td>${esc(p.kind)}</td><td>${p.required ? "yes" : "—"}</td><td>${esc(p.description)}</td></tr>`
    )
    .join("");
  return `<details class="tool" ${index === 0 ? "open" : ""}>
    <summary><code>${esc(tool.name)}</code><span class="tool-sum">${esc(tool.summary)}</span></summary>
    <p class="usage">${esc(tool.usage)}</p>
    <table class="params">
      <thead><tr><th>param</th><th>type</th><th>req</th><th>description</th></tr></thead>
      <tbody>${rows}</tbody>
    </table>
    <p class="returns"><span class="dim">returns</span> ${esc(tool.returns)}</p>
  </details>`;
}

function errText(error) {
  if (!error) return "unknown error";
  const detail =
    error.message ||
    error.reason ||
    (error.seconds != null ? `${error.seconds}s` : "") ||
    error.name ||
    "";
  return detail ? `${error.kind}: ${detail}` : error.kind;
}

function renderRoute(report) {
  const ms = Math.max(0.1, report.elapsedUs / 1000).toFixed(1);
  if (report.error) {
    $("route-summary").textContent = `parse error · ${ms} ms`;
    $("route-out").innerHTML = `<div class="outcome bad"><div class="oc-head"><b>parse</b><span class="st">error</span><span class="grow"></span><span class="dim">${ms} ms</span></div><pre>${esc(errText(report.error))}</pre></div>`;
    return;
  }
  const ok = report.outcomes.filter((o) => o.ok).length;
  $("route-summary").textContent = `${report.calls.length} calls · ${ok} ok · ${ms} ms`;
  $("route-out").innerHTML = report.outcomes
    .map((outcome) => {
      const header = `<div class="oc-head"><b>${esc(outcome.name)}</b><span class="st">${outcome.ok ? "ok" : "failed"}</span><span class="grow"></span><span class="dim">${(outcome.durationUs / 1000).toFixed(1)} ms</span></div>`;
      const body = outcome.ok ? outcome.output : errText(outcome.error);
      return `<div class="outcome ${outcome.ok ? "good" : "bad"}">${header}<pre>${esc(body)}</pre></div>`;
    })
    .join("");
}

async function runRoute() {
  const text = $("route-input").value;
  if (!text.trim()) return;
  $("route-summary").textContent = "running…";
  try {
    renderRoute(await api("/api/route", { method: "POST", body: JSON.stringify({ text }) }));
  } catch (err) {
    $("route-summary").textContent = String(err);
  }
}

const SAMPLE = [
  "```tool read_file",
  '{"path": "crates/harness-tools/src/lib.rs", "limit": 24}',
  "```",
  "",
  "```tool search",
  '{"pattern": "fn dispatch", "max_results": 5}',
  "```",
].join("\n");

/* ---------- wiring ---------- */

document.addEventListener("click", async (e) => {
  const trace = e.target.closest("[data-trace]");
  if (trace) {
    await showTrace(trace.dataset.trace);
    return;
  }
  const restore = e.target.closest("[data-sb-restore]");
  if (restore) {
    await api("/api/sandbox/restore", { method: "POST", body: JSON.stringify({ id: restore.dataset.sbRestore }) });
    await loadSandbox();
    await loadLoop();
    await loadEval();
    await loadProvider();
    try {
      S.session = localStorage.getItem("sim_harn:session");
    } catch {
      S.session = null;
    }
    renderSession();
    try {
      setLogCollapsed(localStorage.getItem("sim_harn:logCollapsed") === "1");
    } catch {
      /* private mode */
    }
    return;
  }
  const drop = e.target.closest("[data-sb-drop]");
  if (drop) {
    await api("/api/sandbox/drop", { method: "POST", body: JSON.stringify({ id: drop.dataset.sbDrop }) });
    await loadSandbox();
    await loadLoop();
    await loadEval();
    await loadProvider();
    try {
      S.session = localStorage.getItem("sim_harn:session");
    } catch {
      S.session = null;
    }
    renderSession();
    try {
      setLogCollapsed(localStorage.getItem("sim_harn:logCollapsed") === "1");
    } catch {
      /* private mode */
    }
    return;
  }
  const toggle = e.target.closest("[data-toggle]");
  if (toggle) {
    S.hideExcluded = !S.hideExcluded;
    render();
    return;
  }
  const pin = e.target.closest("[data-pin]");
  if (pin) {
    const seq = Number(pin.dataset.pin);
    const on = pin.classList.contains("on");
    mutate("/api/pin", { seq, pinned: !on });
    return;
  }
  const ex = e.target.closest("[data-expand]");
  if (ex) {
    const k = ex.dataset.expand;
    if (S.open.has(k)) S.open.delete(k);
    else S.open.add(k);
    render();
    return;
  }
  const tab = e.target.closest("[data-tab]");
  if (tab) {
    S.tab = tab.dataset.tab;
    render();
  }
});

$("log-collapse").onclick = () => setLogCollapsed(true);
$("log-expand").onclick = () => setLogCollapsed(false);
document.addEventListener("keydown", (e) => {
  if (e.key !== "[" || e.metaKey || e.ctrlKey || e.altKey) return;
  const target = e.target;
  if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable)) return;
  setLogCollapsed(!S.logCollapsed);
});

$("pv-preset").onchange = applyPreset;
$("pv-save").onclick = saveProvider;
$("pv-test").onclick = testProvider;

$("eval-run").onclick = runEval;
$("eval-refresh").onclick = loadEval;

$("loop-run").onclick = runLoop;
$("loop-new").onclick = () => {
  resetSession();
  $("loop-report").innerHTML = `<div class="diff-empty">no run yet</div>`;
};
$("loop-cancel").onclick = cancelRun;
$("loop-task").addEventListener("keydown", (e) => {
  if (e.key === "Enter") runLoop();
});

$("sb-run").onclick = sbRun;
$("sb-snap").onclick = sbSnapshot;
$("sb-clean").onclick = sbCleanup;
$("sb-cmd").value = "id; echo routes=$(wc -l < /proc/net/route); ls / | tr '\\n' ' '; touch /usr/x 2>&1 || true";
$("sb-cmd").addEventListener("keydown", (e) => {
  if (e.key === "Enter") sbRun();
});

$("route-run").onclick = runRoute;
$("route-input").value = SAMPLE;
$("route-input").addEventListener("keydown", (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") runRoute();
});

$("add-tool").onclick = () => mutate("/api/simulate/tool");
$("add-turn").onclick = () => mutate("/api/simulate/turn");
$("reset").onclick = () => mutate("/api/reset");
$("copy").onclick = async () => {
  if (!S.data) return;
  await navigator.clipboard.writeText(S.data.plan.prompt);
  $("copy").textContent = "copied";
  setTimeout(() => render(), 900);
};

function pushConfig(patch) {
  clearTimeout(patchTimer);
  patchTimer = setTimeout(() => {
    applyFrom(api("/api/config", { method: "PATCH", body: JSON.stringify(patch) })).catch(console.error);
  }, 140);
}

$("budget").addEventListener("input", (e) => {
  const v = Number(e.target.value);
  $("budget-out").textContent = fmt(v);
  pushConfig({ budgetTokens: v });
});
$("toolcap").addEventListener("input", (e) => {
  const v = Number(e.target.value);
  $("toolcap-out").textContent = fmt(v);
  pushConfig({ maxToolTokens: v });
});

load();
async function load() {
  try {
    await applyFrom(api("/api/state"));
    await loadSandbox();
    await loadLoop();
    await loadEval();
    await loadProvider();
    try {
      S.session = localStorage.getItem("sim_harn:session");
    } catch {
      S.session = null;
    }
    renderSession();
    try {
      setLogCollapsed(localStorage.getItem("sim_harn:logCollapsed") === "1");
    } catch {
      /* private mode */
    }
  } catch (err) {
    $("foot-stats").textContent = "daemon unreachable";
    console.error(err);
  }
}
