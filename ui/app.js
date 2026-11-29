const $ = (selector) => document.querySelector(selector);
const state = { presets: [], provider: null, run: null };
let apiToken = null;

async function daemonToken() {
  if (apiToken) return apiToken;
  const response = await fetch("/api/token");
  if (!response.ok) throw new Error(`token: ${response.status}`);
  const body = await response.json();
  apiToken = body.token;
  return apiToken;
}

async function api(path, options = {}) {
  const headers = new Headers(options.headers || {});
  if (options.body) headers.set("content-type", "application/json");
  const method = (options.method || "GET").toUpperCase();
  if (method !== "GET") headers.set("x-sim-harn-token", await daemonToken());
  const response = await fetch(path, {
    ...options,
    headers,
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
const JOB_POLL_MS = 600;
const chatState = {
  session: localStorage.getItem("simHarn.session") || null,
  sessions: [],
  job: null,
  cancelAt: 0,
  lastPrompt: null,
  approval: null,
  busy: false,
};

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function formatWhen(value) {
  if (value === undefined || value === null || value === "") return "";
  const raw = Number(value);
  if (!Number.isFinite(raw)) return String(value);
  const date = new Date(raw > 1e12 ? raw : raw * 1000);
  return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString();
}

function renderSessionBadge() {
  const badge = $("#chat-session");
  if (badge) badge.textContent = chatState.session || "new session";
}

function setSession(id) {
  chatState.session = id || null;
  if (chatState.session) localStorage.setItem("simHarn.session", chatState.session);
  else localStorage.removeItem("simHarn.session");
  renderSessionBadge();
  const select = $("#chat-session-select");
  if (select) select.value = chatState.session || "";
}

function sessionOption(item) {
  const bits = [item.id];
  if (item.hasSnapshot) bits.push("snapshot");
  if (Array.isArray(item.grants) && item.grants.length) bits.push(`${item.grants.length} grant(s)`);
  const when = formatWhen(item.updatedAt);
  return `<option value="${escapeHtml(item.id)}">${escapeHtml(bits.join(" · "))}${
    when ? ` — ${escapeHtml(when)}` : ""
  }</option>`;
}

function renderSessionOptions() {
  const sessions = chatState.sessions || [];
  const chatSelect = $("#chat-session-select");
  let options = `<option value="">new session</option>` + sessions.map(sessionOption).join("");
  if (chatState.session && !sessions.some((item) => item.id === chatState.session)) {
    options += `<option value="${escapeHtml(chatState.session)}">${escapeHtml(chatState.session)} (current)</option>`;
  }
  chatSelect.innerHTML = options;
  chatSelect.value = chatState.session || "";

  const runsSelect = $("#runs-session-select");
  const previous = runsSelect.value;
  runsSelect.innerHTML = `<option value="">select a session</option>` + sessions.map(sessionOption).join("");
  if (previous && sessions.some((item) => item.id === previous)) runsSelect.value = previous;
}

async function loadSessions() {
  try {
    const data = await api("/api/sessions");
    chatState.sessions = Array.isArray(data) ? data : data && Array.isArray(data.sessions) ? data.sessions : [];
  } catch {
    chatState.sessions = [];
  }
  renderSessionOptions();
}

function renderSessionSummary(id) {
  const target = $("#runs-session");
  if (!id) {
    target.textContent = "Choose a session to inspect its stored summary.";
    return;
  }
  const item = (chatState.sessions || []).find((session) => session.id === id);
  if (!item) {
    target.textContent = "This session is no longer in the daemon list.";
    return;
  }
  const parts = [`<div><code>${escapeHtml(item.id)}</code></div>`];
  if (item.updatedAt) parts.push(`<div>updated ${escapeHtml(formatWhen(item.updatedAt))}</div>`);
  parts.push(`<div>snapshot ${item.hasSnapshot ? "available" : "none"}</div>`);
  if (Array.isArray(item.grants) && item.grants.length) {
    parts.push(`<div>grants: ${item.grants.map((grant) => `<code>${escapeHtml(grant)}</code>`).join(" ")}</div>`);
  }
  const transcript = item.transcript || item.text || item.preview || item.lastText;
  if (transcript) {
    parts.push(`<pre class="session-text">${escapeHtml(transcript)}</pre>`);
  } else {
    parts.push(`<details><summary>raw summary</summary><pre>${pretty(item)}</pre></details>`);
  }
  target.innerHTML = parts.join("");
}

function clearTranscript(note) {
  $("#chat-log").innerHTML = note ? `<p class="muted">${escapeHtml(note)}</p>` : "";
}

function setBusy(busy) {
  chatState.busy = busy;
  $("#chat-send").disabled = busy;
  $("#chat-harness").disabled = busy;
  $("#chat-session-select").disabled = busy;
  if (!busy) $("#chat-stop").disabled = true;
  $("#chat-prompt").disabled = false;
}

function endJob() {
  chatState.job = null;
  chatState.cancelAt = 0;
  setBusy(false);
}

function hideApproval() {
  chatState.approval = null;
  $("#chat-approval").classList.add("hidden");
  $("#chat-approval-prefix").value = "";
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

function stepType(step) {
  return step.kind || step.type || "step";
}

function renderSteps(container, steps) {
  if (!container) return;
  if (!steps || !steps.length) {
    container.innerHTML = "";
    return;
  }
  const rows = steps
    .map((step) => {
      const ok = step.ok === undefined || step.ok === null ? `<span class="muted">…</span>` : status(Boolean(step.ok), step.ok ? "ok" : "fail");
      return `<tr>
        <td><code>${escapeHtml(stepType(step))}</code></td>
        <td>${ok}</td>
        <td>${escapeHtml(step.label || "")}</td>
        <td>${escapeHtml(String(step.detail || "").slice(0, 600))}</td>
      </tr>`;
    })
    .join("");
  container.innerHTML = `<table class="step-table">
    <thead><tr><th>type</th><th>ok</th><th>label</th><th>detail</th></tr></thead>
    <tbody>${rows}</tbody>
  </table>`;
}

function renderOutcomeMeta(container, outcome) {
  if (!container) return;
  const bits = [];
  if (outcome.status) bits.push(status(outcome.status !== "failed", outcome.status));
  if (outcome.turns !== undefined) bits.push(`turns ${outcome.turns}`);
  if (outcome.toolCalls !== undefined) bits.push(`tools ${outcome.toolCalls}`);
  if (outcome.tokensIn !== undefined || outcome.tokensOut !== undefined) {
    bits.push(`${outcome.tokensIn || 0} in / ${outcome.tokensOut || 0} out tokens`);
  }
  if (Number.isFinite(outcome.estimatedCostUsd) && outcome.estimatedCostUsd > 0) {
    bits.push(`~$${outcome.estimatedCostUsd.toFixed(4)}`);
  }
  if (outcome.durationMs !== undefined) bits.push(`${outcome.durationMs} ms`);
  if (outcome.blocked) bits.push(`${outcome.blocked} blocked`);
  if (outcome.approvalsRequired) bits.push(`${outcome.approvalsRequired} approval(s)`);
  container.innerHTML = `<div class="msg-meta-line muted small">${bits.join(" · ")}</div>`;
  const files = Array.isArray(outcome.filesChanged) ? outcome.filesChanged : [];
  if (files.length) {
    const fileLine = document.createElement("div");
    fileLine.className = "files-changed";
    fileLine.innerHTML = `<span class="muted small">files changed</span> ${files
      .map((path) => `<code>${escapeHtml(path)}</code>`)
      .join(" ")}`;
    container.appendChild(fileLine);
  }
}

function addMessage(role, text, steps = [], outcome = null) {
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
  const stepsWrap = document.createElement("div");
  stepsWrap.className = "live-steps";
  const meta = document.createElement("div");
  meta.className = "msg-meta";
  box.appendChild(who);
  box.appendChild(body);
  box.appendChild(stepsWrap);
  box.appendChild(meta);
  renderSteps(stepsWrap, steps);
  if (outcome) renderOutcomeMeta(meta, outcome);
  log.appendChild(box);
  log.scrollTop = log.scrollHeight;
  return { box, body, steps: stepsWrap, meta };
}

function normalizeJobSteps(job) {
  if (!job) return [];
  if (Array.isArray(job.steps)) return job.steps;
  if (job.outcome && Array.isArray(job.outcome.steps)) return job.outcome.steps;
  return [];
}

function showUndo(view, snapshotId) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "ghost undo-btn";
  button.textContent = "Undo turn";
  const note = document.createElement("span");
  note.className = "muted small undo-note";
  view.meta.appendChild(button);
  view.meta.appendChild(note);
  button.addEventListener("click", async () => {
    const session = chatState.session;
    if (!session) {
      note.textContent = "no session to undo";
      return;
    }
    button.disabled = true;
    note.textContent = "restoring…";
    try {
      const result = await api(`/api/sessions/${encodeURIComponent(session)}/undo`, {
        method: "POST",
        body: "{}",
      });
      const restored = (result && (result.restored || result.snapshot || result.snapshotId)) || snapshotId;
      note.textContent = `restored snapshot ${restored}`;
      setChatStatus(`restored snapshot ${restored}`);
      loadRuns();
    } catch (error) {
      note.textContent = error.message;
      button.disabled = false;
    }
  });
}

function showApproval(outcome) {
  const steps = Array.isArray(outcome.steps) ? outcome.steps : [];
  const pending = Array.isArray(outcome.pendingApprovals) ? outcome.pendingApprovals[0] : null;
  const guard = [...steps].reverse().find((step) => {
    const type = stepType(step);
    return /guard/i.test(type) || /approval|denied/i.test(String(step.detail || ""));
  });
  const hint = $("#chat-approval-hint");
  const command = pending?.arguments?.command;
  if (pending) {
    hint.textContent = `${pending.tool}: ${command || JSON.stringify(pending.arguments || {})} — ${pending.reason}`;
  } else if (guard) {
    hint.textContent = `${stepType(guard)} · ${guard.label || ""}: ${String(guard.detail || "").slice(0, 600)}`;
  } else {
    hint.textContent = `${outcome.approvalsRequired || 1} step(s) need approval before the turn can continue.`;
  }
  chatState.approval = {
    sessionId: outcome.sessionId || chatState.session,
    prompt: chatState.lastPrompt,
  };
  $("#chat-approval").classList.remove("hidden");
  const prefix = $("#chat-approval-prefix");
  prefix.value = command || pending?.tool || "";
  prefix.focus();
}

function failTurn(view, message) {
  view.body.classList.remove("muted");
  view.body.textContent = message;
  view.box.classList.add("system");
  setChatStatus("failed");
}

function finishDone(job, view) {
  const outcome = job.outcome || {};
  renderSteps(view.steps, normalizeJobSteps(job));
  view.body.classList.remove("muted");
  view.body.textContent = outcome.text || outcome.reason || "(no reply)";
  if (outcome.reason && outcome.text && outcome.reason !== outcome.text) {
    const reason = document.createElement("div");
    reason.className = "muted small";
    reason.textContent = outcome.reason;
    view.box.insertBefore(reason, view.meta);
  }
  renderOutcomeMeta(view.meta, outcome);
  if (outcome.sessionId) {
    setSession(outcome.sessionId);
    loadSessions();
  }
  loadRuns();
  const bits = [outcome.status || "done"];
  if (outcome.turns !== undefined) bits.push(`${outcome.turns} turn(s)`);
  if (outcome.toolCalls !== undefined) bits.push(`${outcome.toolCalls} tool(s)`);
  if (outcome.durationMs !== undefined) bits.push(`${outcome.durationMs} ms`);
  if (outcome.blocked) bits.push(`${outcome.blocked} blocked`);
  if (outcome.approvalsRequired) bits.push(`${outcome.approvalsRequired} approval(s)`);
  if (Array.isArray(outcome.filesChanged) && outcome.filesChanged.length) {
    bits.push(`${outcome.filesChanged.length} file(s) changed`);
  }
  setChatStatus(bits.join(" · "));
  if (outcome.snapshot) showUndo(view, outcome.snapshot);
  if (Number(outcome.approvalsRequired || 0) > 0) showApproval(outcome);
  else hideApproval();
  $("#chat-log").scrollTop = $("#chat-log").scrollHeight;
}

async function pollJob(jobId, view) {
  let failures = 0;
  while (chatState.job === jobId) {
    let job;
    try {
      job = await api(`/api/chat/jobs/${encodeURIComponent(jobId)}`);
      failures = 0;
    } catch (error) {
      failures += 1;
      if (failures >= 5) {
        failTurn(view, `lost contact with job ${jobId}: ${error.message}`);
        endJob();
        return;
      }
      setChatStatus(`poll failed (${failures}/5): ${error.message}`);
      await sleep(JOB_POLL_MS);
      continue;
    }
    renderSteps(view.steps, normalizeJobSteps(job));
    const status = String(job.status || "").toLowerCase();
    if (status === "running" || status === "queued" || status === "pending" || !status) {
      view.body.classList.add("muted");
      view.body.textContent = chatState.cancelAt ? "cancelling…" : "running…";
      if (chatState.cancelAt && Date.now() - chatState.cancelAt > 15000) {
        view.body.classList.remove("muted");
        view.body.textContent = "stopped (cancel acknowledged; the job did not report a final state)";
        setChatStatus("stopped");
        endJob();
        return;
      }
      await sleep(JOB_POLL_MS);
      continue;
    }
    if (status === "error" || status === "failed") {
      if (chatState.cancelAt) {
        view.body.classList.remove("muted");
        view.body.textContent = "stopped";
        setChatStatus("stopped");
      } else {
        failTurn(view, job.error || (job.outcome && job.outcome.reason) || "job failed");
      }
      endJob();
      return;
    }
    if (status === "cancelled" || status === "canceled") {
      view.body.classList.remove("muted");
      view.body.textContent = "stopped";
      setChatStatus("stopped");
      endJob();
      return;
    }
    finishDone(job, view);
    endJob();
    return;
  }
}

async function startTurn(prompt, { addUser = true } = {}) {
  if (chatState.job) {
    setChatStatus("a turn is already running");
    return;
  }
  chatState.lastPrompt = prompt;
  hideApproval();
  if (addUser) addMessage("user", prompt);
  const view = addMessage("assistant", "starting…", []);
  view.body.classList.add("muted");
  setBusy(true);
  $("#chat-stop").disabled = false;
  setChatStatus("starting job…");
  try {
    const body = { prompt };
    if (chatState.session) body.session = chatState.session;
    const harness = $("#chat-harness").value;
    if (harness) body.harness = harness;
    const created = await api("/api/chat/jobs", { method: "POST", body: JSON.stringify(body) });
    const jobId = created && (created.jobId || created.id);
    if (!jobId) throw new Error("daemon did not return a job id");
    chatState.job = jobId;
    $("#chat-stop").disabled = false;
    await pollJob(jobId, view);
  } catch (error) {
    failTurn(view, error.message);
    endJob();
  }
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
  if (chatState.job) {
    setChatStatus("wait for the running turn before starting a new session");
    return;
  }
  setSession(null);
  hideApproval();
  clearTranscript("New session. The previous transcript stays on disk under .sim_harn/sessions.");
  setChatStatus("");
  $("#chat-prompt").focus();
});

$("#chat-session-select").addEventListener("change", (event) => {
  const id = event.target.value;
  if (chatState.job) {
    setChatStatus("wait for the running turn before switching sessions");
    event.target.value = chatState.session || "";
    return;
  }
  if (!id) {
    setSession(null);
    clearTranscript("New session. The previous transcript stays on disk under .sim_harn/sessions.");
    hideApproval();
    setChatStatus("");
    return;
  }
  setSession(id);
  hideApproval();
  clearTranscript(`Resumed session ${id}. The transcript starts fresh in this view.`);
  setChatStatus("");
  $("#chat-prompt").focus();
});

$("#chat-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const prompt = $("#chat-prompt").value.trim();
  if (!prompt) return;
  $("#chat-prompt").value = "";
  startTurn(prompt);
});

$("#chat-stop").addEventListener("click", async () => {
  const jobId = chatState.job;
  if (!jobId) return;
  $("#chat-stop").disabled = true;
  setChatStatus("requesting cancel…");
  try {
    await api(`/api/chat/jobs/${encodeURIComponent(jobId)}/cancel`, { method: "POST", body: "{}" });
    chatState.cancelAt = Date.now();
    setChatStatus("cancel requested…");
  } catch (error) {
    setChatStatus(`cancel failed: ${error.message}`);
    $("#chat-stop").disabled = false;
  }
});

$("#chat-approve").addEventListener("click", async () => {
  const approval = chatState.approval;
  if (!approval || !approval.sessionId) {
    setChatStatus("approval needs a session id");
    return;
  }
  const prefix = $("#chat-approval-prefix").value.trim();
  const approve = $("#chat-approve");
  const deny = $("#chat-deny");
  approve.disabled = true;
  deny.disabled = true;
  setChatStatus("recording approval…");
  try {
    const result = await api(`/api/sessions/${encodeURIComponent(approval.sessionId)}/approve`, {
      method: "POST",
      body: JSON.stringify({ prefix }),
    });
    const grants = result && Array.isArray(result.grants) ? result.grants.length : 0;
    hideApproval();
    setChatStatus(`approved${grants ? ` (${grants} grant(s))` : ""}; retrying the last prompt…`);
    if (approval.prompt) await startTurn(approval.prompt, { addUser: false });
    else setChatStatus("approval recorded; no prompt to retry");
  } catch (error) {
    setChatStatus(`approval failed: ${error.message}`);
  } finally {
    approve.disabled = false;
    deny.disabled = false;
  }
});

$("#chat-deny").addEventListener("click", () => {
  hideApproval();
  setChatStatus("approval denied");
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
    if (button.dataset.tab === "sim") {
      loadSimSummary();
      loadSim();
    }
    if (button.dataset.tab === "chat") {
      loadHarnesses();
      loadSessions();
    }
    if (button.dataset.tab === "runs") {
      loadRuns();
      loadSessions();
    }
  });
}

$("#runs-session-select").addEventListener("change", (event) => {
  renderSessionSummary(event.target.value);
});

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
async function loadSimSummary() {
  try {
    const summary = await api("/api/sim/summary");
    if (!summary.records) {
      $("#sim-summary").innerHTML =
        `<span class="muted">No SIM ledgers yet. Run a chat turn or a harness-improvement round to start measuring.</span>`;
      return;
    }
    const domains = (summary.domains || []).map(escapeHtml).join(", ") || "—";
    $("#sim-summary").innerHTML = `
      <div class="row">
        <span class="badge">${summary.records} ledgers</span>
        <span class="badge">${summary.problems} problems</span>
        <span class="badge">${summary.attempts} attempts</span>
        <span class="badge">${summary.accepted} accepted</span>
        <span class="badge">${summary.acceptedPassRate.toFixed(1)}% accepted pass rate</span>
      </div>
      <p class="small muted">
        Accepted SIM edits fixed <strong>${summary.fixed}</strong> predicted cases and missed
        <strong>${summary.missed}</strong>; domains: ${domains}.
      </p>`;
  } catch (error) {
    $("#sim-summary").textContent = `SIM summary: ${error.message}`;
  }
}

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

renderSessionBadge();
loadHealth();
loadRuns();
loadHarnesses();
loadSessions();
