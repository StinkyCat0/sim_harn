const $ = (selector) => document.querySelector(selector);
const state = { presets: [], provider: null, run: null };

async function api(path, options = {}) {
  const response = await fetch(path, {
    headers: options.body ? { "content-type": "application/json" } : undefined,
    ...options,
  });
  const text = await response.text();
  let body;
  try {
    body = text ? JSON.parse(text) : null;
  } catch {
    body = text;
  }
  if (!response.ok) {
    const detail = typeof body === "string" ? body : JSON.stringify(body);
    throw new Error(`${response.status}: ${detail}`);
  }
  return body;
}

function escapeHtml(value) {
  return String(value ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function pretty(value) {
  return escapeHtml(JSON.stringify(value, null, 2));
}

function bytes(n) {
  if (!Number.isFinite(n)) return "?";
  if (n < 1024) return `${n} B`;
  if (n < 1024 ** 2) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / 1024 ** 2).toFixed(1)} MiB`;
}

function status(ok, text) {
  return `<span class="${ok ? "ok" : "bad"}">${escapeHtml(text)}</span>`;
}

/* chat */
const chatState = {
  session: localStorage.getItem("simHarn.session") || null,
};

if (chatState.session) {
  $("#chat-session").textContent = chatState.session;
}

async function loadHarnesses() {
  const select = $("#chat-harness");
  try {
    const harnesses = await api("/api/harnesses");
    if (!harnesses.length) {
      select.innerHTML = `<option value="">no harness — run sim_harn init</option>`;
      return;
    }
    const current = select.value;
    select.innerHTML = harnesses
      .map((name) => `<option value="${escapeHtml(name)}">${escapeHtml(name)}</option>`)
      .join("");
    if (harnesses.includes(current)) select.value = current;
    else if (harnesses.includes("coding-default")) select.value = "coding-default";
  } catch (error) {
    select.innerHTML = `<option value="">${escapeHtml(error.message)}</option>`;
  }
}

function addMessage(role, text, steps = []) {
  const log = $("#chat-log");
  const placeholder = log.querySelector("p.muted");
  if (placeholder) placeholder.remove();
  const box = document.createElement("div");
  box.className = `msg ${role}`;
  const who = document.createElement("div");
  who.className = "who";
  who.textContent = role === "user" ? "you" : role === "assistant" ? "agent" : "error";
  const body = document.createElement("div");
  body.className = "body";
  body.textContent = text;
  box.appendChild(who);
  box.appendChild(body);
  if (steps.length) {
    const details = document.createElement("details");
    details.className = "steps";
    const summary = document.createElement("summary");
    summary.textContent = `${steps.length} step(s)`;
    details.appendChild(summary);
    const table = document.createElement("table");
    table.className = "trace-table";
    table.innerHTML = `<thead><tr><th>ok</th><th>kind</th><th>label</th><th>detail</th></tr></thead><tbody>${steps
      .map(
        (step) => `<tr>
          <td>${status(step.ok, step.ok ? "ok" : "fail")}</td>
          <td><code>${escapeHtml(step.kind)}</code></td>
          <td>${escapeHtml(step.label)}</td>
          <td>${escapeHtml((step.detail || "").slice(0, 400))}</td>
        </tr>`,
      )
      .join("")}</tbody>`;
    details.appendChild(table);
    box.appendChild(details);
  }
  log.appendChild(box);
  log.scrollTop = log.scrollHeight;
}

function setChatStatus(text) {
  $("#chat-status").textContent = text;
}

$("#chat-sim").addEventListener("click", () => {
  if (!chatState.session) {
    setChatStatus("no session yet");
    return;
  }
  $("#sim-run").value = chatState.session;
  document.querySelector('#tabs button[data-tab="sim"]').click();
});

$("#chat-new").addEventListener("click", () => {
  chatState.session = null;
  localStorage.removeItem("simHarn.session");
  $("#chat-session").textContent = "new session";
  $("#chat-log").innerHTML =
    `<p class="muted">New session. The previous transcript stays on disk under .sim_harn/sessions.</p>`;
  setChatStatus("");
  $("#chat-prompt").focus();
});

$("#chat-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const prompt = $("#chat-prompt").value.trim();
  if (!prompt) return;
  const button = event.target.querySelector("button");
  const harness = $("#chat-harness").value || undefined;
  addMessage("user", prompt);
  $("#chat-prompt").value = "";
  button.disabled = true;
  setChatStatus("running tools…");
  try {
    const outcome = await api("/api/chat", {
      method: "POST",
      body: JSON.stringify({
        prompt,
        session: chatState.session || undefined,
        harness,
      }),
    });
    chatState.session = outcome.sessionId;
    localStorage.setItem("simHarn.session", outcome.sessionId);
    $("#chat-session").textContent = outcome.sessionId;
    addMessage(
      outcome.status === "completed" ? "assistant" : "system",
      outcome.text || outcome.reason,
      outcome.steps,
    );
    setChatStatus(
      `${outcome.status} · ${outcome.turns} turn(s) · ${outcome.toolCalls} tool(s) · ${outcome.durationMs} ms` +
        (outcome.blocked ? ` · ${outcome.blocked} blocked` : "") +
        (outcome.approvalsRequired ? ` · ${outcome.approvalsRequired} approval(s)` : ""),
    );
    loadHarnesses();
    loadRuns();
  } catch (error) {
    addMessage("system", error.message);
    setChatStatus("failed");
  } finally {
    button.disabled = false;
    $("#chat-prompt").focus();
  }
});

/* tabs */
for (const button of document.querySelectorAll("#tabs button")) {
  button.addEventListener("click", () => {
    document.querySelectorAll("#tabs button").forEach((b) => b.classList.remove("active"));
    document.querySelectorAll(".panel").forEach((panel) => panel.classList.remove("active"));
    button.classList.add("active");
    $(`#panel-${button.dataset.tab}`).classList.add("active");
    if (button.dataset.tab === "evals") loadEvals();
    if (button.dataset.tab === "sandbox") loadSandbox();
    if (button.dataset.tab === "provider") loadProvider();
    if (button.dataset.tab === "sim") loadSim();
    if (button.dataset.tab === "chat") loadHarnesses();
  });
}

/* health + runs */
async function loadHealth() {
  try {
    const health = await api("/api/health");
    $("#health").textContent = `${health.name} ${health.version}`;
    $("#health").className = "pill";
  } catch (error) {
    $("#health").textContent = "daemon unreachable";
    $("#health").className = "pill bad";
  }
}

async function loadRuns() {
  const list = $("#run-list");
  try {
    const runs = await api("/api/runs");
    if (!runs.length) {
      list.innerHTML = `<li class="muted">No runs yet. Use <code>sim_harn run</code>.</li>`;
      return;
    }
    list.innerHTML = runs
      .map(
        (run) => `<li data-run="${escapeHtml(run.runId)}">
          <strong>${escapeHtml(run.runId)}</strong>
          <small>${escapeHtml(run.domain)} · ${run.traceBytes ? bytes(run.traceBytes) : "no trace"}</small>
          <small>${escapeHtml(run.task)}</small>
        </li>`,
      )
      .join("");
    list.querySelectorAll("[data-run]").forEach((item) =>
      item.addEventListener("click", () => selectRun(item.dataset.run)),
    );
  } catch (error) {
    list.innerHTML = `<li class="bad">${escapeHtml(error.message)}</li>`;
  }
}

async function selectRun(id) {
  document
    .querySelectorAll("#run-list li")
    .forEach((item) => item.classList.toggle("active", item.dataset.run === id));
  $("#run-title").textContent = id;
  try {
    const detail = await api(`/api/runs/${encodeURIComponent(id)}`);
    $("#run-manifest").innerHTML = pretty(detail.manifest);
    const trace = await api(`/api/runs/${encodeURIComponent(id)}/trace`);
    renderTrace(trace.text);
  } catch (error) {
    $("#run-manifest").textContent = error.message;
    $("#trace").textContent = "";
  }
}

function renderTrace(text) {
  const rows = text
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      try {
        const record = JSON.parse(line);
        const { v, ts, runId, turn, step, type, ...rest } = record;
        return `<tr><td class="num">${turn}</td><td class="num">${step}</td><td><code>${escapeHtml(type)}</code></td><td>${pretty(rest)}</td></tr>`;
      } catch {
        return `<tr><td colspan="4">${escapeHtml(line)}</td></tr>`;
      }
    })
    .join("");
  $("#trace").innerHTML = rows
    ? `<table class="trace-table"><thead><tr><th>turn</th><th>step</th><th>type</th><th>fields</th></tr></thead><tbody>${rows}</tbody></table>`
    : `<span class="muted">Trace is empty.</span>`;
}

/* evals */
async function loadEvals() {
  const list = $("#eval-list");
  try {
    const reports = await api("/api/evals");
    if (!reports.length) {
      list.innerHTML = `<li class="muted">No reports yet. Use <code>sim_harn eval --split evolve</code>.</li>`;
      return;
    }
    list.innerHTML = reports
      .map(
        (report) => `<li data-eval="${escapeHtml(report.runId)}">
          <strong>${report.passed}/${report.total}</strong> <span class="muted">${report.score.toFixed(2)}</span>
          <small>${escapeHtml(report.split)} · ${escapeHtml(report.runId)}</small>
        </li>`,
      )
      .join("");
    list.querySelectorAll("[data-eval]").forEach((item) =>
      item.addEventListener("click", () => selectEval(item.dataset.eval)),
    );
  } catch (error) {
    list.innerHTML = `<li class="bad">${escapeHtml(error.message)}</li>`;
  }
}

async function selectEval(id) {
  $("#eval-title").textContent = id;
  try {
    const report = await api(`/api/evals/${encodeURIComponent(id)}`);
    $("#eval-detail").innerHTML = report.cases
      .map(
        (item) => `<div class="problem">
          <header><strong>${escapeHtml(item.id)}</strong>
            <span class="badge">${escapeHtml(item.status)}</span>
            ${status(item.passed, item.passed ? "pass" : "fail")}</header>
          <div class="muted">turns ${item.turns} · tools ${item.toolCalls} · tokens ${item.tokens} · ${item.durationMs} ms</div>
          <table><thead><tr><th>check</th><th>result</th><th>detail</th></tr></thead><tbody>
          ${item.checks
            .map(
              (check) => `<tr><td><code>${escapeHtml(check.id)}</code></td>
                <td>${status(check.passed, check.passed ? "pass" : "fail")}</td>
                <td>${escapeHtml(check.detail)}</td></tr>`,
            )
            .join("")}
          </tbody></table>
        </div>`,
      )
      .join("");
  } catch (error) {
    $("#eval-detail").textContent = error.message;
  }
}

/* SIM */
async function loadSim() {
  const run = $("#sim-run").value.trim();
  if (!run) {
    $("#sim-body").innerHTML = `<span class="muted">Enter a run id, or load one from the Runs tab.</span>`;
    return;
  }
  try {
    const sim = await api(`/api/sim/${encodeURIComponent(run)}`);
    renderSim(sim);
  } catch (error) {
    $("#sim-body").textContent = error.message;
    $("#sim-meta").textContent = "";
  }
}

function renderSim(sim) {
  const carried = sim.carriedFrom
    ? `<div class="problem"><header><strong>carried from</strong></header>
        <div>arm <code>${escapeHtml(sim.carriedFrom.arm)}</code> · domain <code>${escapeHtml(sim.carriedFrom.domain)}</code> → <code>${escapeHtml(sim.carriedFrom.into)}</code></div></div>`
    : "";
  const aliases = Object.entries(sim.aliases || {});
  const aliasBlock = aliases.length
    ? `<div class="problem"><header><strong>aliases</strong></header><div>${aliases
        .map(([from, to]) => `<code>${escapeHtml(from)}</code> → <code>${escapeHtml(to)}</code>`)
        .join(" · ")}</div></div>`
    : "";
  const problems = (sim.problems || [])
    .map((problem) => {
      const attempts = problem.attempts
        .map(
          (attempt) => `<tr>
            <td><code>${escapeHtml(attempt.attemptId)}</code></td>
            <td class="num">${attempt.round}</td>
            <td class="num">${attempt.sample}</td>
            <td>${status(attempt.accepted, attempt.accepted ? "accepted" : "rejected")}${attempt.backfilled ? ' <span class="badge">backfilled</span>' : ""}</td>
            <td class="num">${attempt.passed}/${attempt.total}</td>
            <td>${escapeHtml(attempt.domain)}</td>
            <td>${escapeHtml((attempt.predicted || []).join(", "))}</td>
            <td>${escapeHtml((attempt.fixed || []).join(", "))}</td>
            <td>${escapeHtml((attempt.missed || []).join(", "))}</td>
            <td>${escapeHtml(attempt.provenance?.runId || "")}</td>
          </tr>`,
        )
        .join("");
      return `<div class="problem">
        <header><strong>${escapeHtml(problem.id)}</strong>
          <span>${escapeHtml(problem.name)}</span>
          <span class="badge">opened round ${problem.openedRound}</span></header>
        <table><thead><tr>
          <th>attempt</th><th>round</th><th>sample</th><th>state</th><th>passed</th>
          <th>domain</th><th>predicted</th><th>fixed</th><th>missed</th><th>run</th>
        </tr></thead><tbody>${attempts}</tbody></table>
      </div>`;
    })
    .join("");
  $("#sim-meta").innerHTML = `nextId ${sim.nextId} · ${sim.problems.length} problem(s) · ${aliases.length} alias(es)`;
  $("#sim-body").innerHTML = carried + aliasBlock + (problems || `<span class="muted">No problems recorded.</span>`);
}

/* sandbox */
async function loadSandbox() {
  try {
    const sandbox = await api("/api/sandbox");
    const caps = sandbox.capabilities;
    $("#sandbox-caps").innerHTML = `
      <div>backend <strong>${escapeHtml(caps.backend)}</strong> ${caps.version ? escapeHtml(caps.version) : ""}</div>
      <div>filesystem isolated ${status(caps.filesystemIsolated, caps.filesystemIsolated ? "yes" : "no")}
        · network allowed ${caps.networkAllowed ? "yes" : "no"}</div>
      <div>workspace ${escapeHtml(caps.workspace)} · ${bytes(sandbox.usageBytes)}</div>
      <div class="muted small">snapshots: ${sandbox.snapshots.length}</div>`;
  } catch (error) {
    $("#sandbox-caps").textContent = error.message;
  }
}

$("#exec-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const command = $("#exec-command").value.trim();
  if (!command) return;
  $("#exec-output").textContent = "running…";
  try {
    const exec = await api("/api/sandbox/exec", {
      method: "POST",
      body: JSON.stringify({ command }),
    });
    $("#exec-output").textContent = [
      `exit=${exec.exit ?? "signal"} backend=${exec.backend} ${exec.durationMs}ms${exec.timedOut ? " TIMED OUT" : ""}`,
      "--- stdout ---",
      exec.stdout,
      "--- stderr ---",
      exec.stderr,
    ].join("\n");
  } catch (error) {
    $("#exec-output").textContent = error.message;
  }
});

/* provider */
async function loadProvider() {
  try {
    const state = await api("/api/provider");
    state.presets = state.presets || [];
    window.simPresets = state;
    const select = $("#preset");
    select.innerHTML =
      `<option value="">custom</option>` +
      state.presets
        .map((preset) => `<option value="${escapeHtml(preset.id)}">${escapeHtml(preset.label)}</option>`)
        .join("");
    if (state.provider) {
      $("#provider-state").innerHTML = `configured from <strong>${escapeHtml(state.source || "file")}</strong> · model <code>${escapeHtml(state.provider.model)}</code> · ${authSummary(state)}`;
      select.value = state.provider.preset || "";
      $("#model").value = state.provider.model || "";
      $("#base-url").value = state.provider.baseUrl || "";
    } else {
      $("#provider-state").textContent = "No provider configured. Choose a preset, enter a key, and save.";
    }
  } catch (error) {
    $("#provider-state").textContent = error.message;
  }
}

function authSummary(state) {
  if (state.provider.auth !== "subscription") return `key ${state.provider.hasKey ? "stored" : "missing"}`;
  const id = state.provider.kind === "anthropic" ? "anthropic" : "openai";
  const login = (state.subscriptions || []).find((item) => item.id === id);
  if (!login?.loggedIn) return `${escapeHtml(login?.label || id)} subscription · not logged in, run <code>sim_harn login ${id}</code>`;
  return `${escapeHtml(login.label)} subscription${login.email ? ` · ${escapeHtml(login.email)}` : ""}`;
}

$("#preset").addEventListener("change", () => {
  const preset = (window.simPresets?.presets || []).find((item) => item.id === $("#preset").value);
  if (!preset) return;
  $("#model").value = preset.model;
  $("#base-url").value = preset.baseUrl;
});

$("#provider-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const preset = window.simPresets?.presets?.find((item) => item.id === $("#preset").value);
  const body = {
    preset: $("#preset").value || undefined,
    kind: preset?.kind,
    model: $("#model").value,
    baseUrl: $("#base-url").value,
    apiKey: $("#api-key").value || undefined,
  };
  $("#provider-result").textContent = "saving…";
  try {
    await api("/api/provider", { method: "POST", body: JSON.stringify(body) });
    $("#api-key").value = "";
    $("#provider-result").textContent = "saved";
    loadProvider();
  } catch (error) {
    $("#provider-result").textContent = error.message;
  }
});

$("#provider-test").addEventListener("click", async () => {
  $("#provider-result").textContent = "calling the model…";
  try {
    const result = await api("/api/provider/test", { method: "POST", body: "{}" });
    $("#provider-result").textContent = result.ok
      ? `ok ${result.latencyMs}ms · ${result.text}`
      : `failed: ${result.error}`;
  } catch (error) {
    $("#provider-result").textContent = error.message;
  }
});

$("#sim-form").addEventListener("submit", (event) => {
  event.preventDefault();
  loadSim();
});

loadHealth();
loadRuns();
loadHarnesses();
