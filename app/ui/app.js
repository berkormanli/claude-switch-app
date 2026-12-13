"use strict";

const T = window.__TAURI__;
const invoke = (cmd, args) => T.core.invoke(cmd, args);
const listen = (ev, cb) => T.event.listen(ev, (e) => cb(e.payload));
const $ = (id) => document.getElementById(id);

function esc(s) {
  return String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}
function show(el, on) { el.hidden = !on; }
function errText(e) { return typeof e === "string" ? e : (e && e.message) || String(e); }
function stripAnsi(s) { return s.replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "").replace(/\x1b\][^\x07]*\x07/g, ""); }
function fmtTime(ms) { return ms ? new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "never"; }
function short(id) { return (id || "").slice(0, 8); }

// ── routing ────────────────────────────────────────────────────────────────

let route = "";
function go(r) {
  route = ["accounts", "add", "sync"].includes(r) ? r : "accounts";
  for (const v of ["accounts", "add", "sync"]) show($("view-" + v), v === route);
  document.querySelectorAll(".tabs a").forEach((a) => a.classList.toggle("active", a.dataset.route === route));
  if (location.hash !== "#" + route) history.replaceState(null, "", "#" + route);
  if (route === "accounts") loadAccounts();
  if (route === "add") enterAdd();
  if (route === "sync") loadSync();
}
window.__route = go;
window.addEventListener("hashchange", () => go(location.hash.slice(1)));

// ── accounts ───────────────────────────────────────────────────────────────

let overview = null;

async function loadAccounts() {
  try {
    overview = await invoke("overview");
    renderAccounts();
  } catch (e) {
    $("account-list").innerHTML = `<li class="error">${esc(errText(e))}</li>`;
  }
}

function renderAccounts() {
  const ov = overview;
  const list = $("account-list");
  if (!ov.accounts.length) {
    list.innerHTML = `<li class="muted">No Claude account found on this computer yet. Use Add Account to sign in.</li>`;
  } else {
    list.innerHTML = ov.accounts.map((a) => {
      const sub = [a.email && a.email !== a.display ? a.email : null, a.orgName, `id ${short(a.id)}`].filter(Boolean).join(" · ");
      const where = [a.hasDesktop || a.current ? "Desktop" : null, a.hasCli || a.cliCurrent ? "CLI" : null].filter(Boolean);
      return `<li data-id="${esc(a.id)}">
        <div class="acct-main">
          <div class="acct-name">${esc(a.display)}${a.current ? '<span class="badge current">current</span>' : ""}${where.map((w) => `<span class="badge">${w}</span>`).join("")}</div>
          <div class="acct-sub">${esc(sub)}</div>
        </div>
        <div class="acct-actions">
          ${a.current ? "" : `<button data-act="switch" ${ov.busy || ov.adding ? "disabled" : ""}>Switch</button>`}
          <button data-act="rename">Rename</button>
          ${a.current || a.cliCurrent ? "" : `<button data-act="remove" class="danger">Remove</button>`}
        </div>
      </li>`;
    }).join("");
  }
  const cur = ov.accounts.find((a) => a.current);
  const cliId = ov.live.cli.uuid;
  const hint = $("cli-hint");
  if (cur && cliId && cliId !== cur.id) {
    hint.innerHTML = `The Claude Code CLI is signed in with a different account (${esc(ov.live.cli.email || short(cliId))}). Switching accounts from the menu brings it in line once that account has a CLI login saved.`;
    show(hint, true);
  } else if (cur && !cliId) {
    hint.textContent = "The Claude Code CLI is not signed in.";
    show(hint, true);
  } else show(hint, false);
}

$("account-list").addEventListener("click", async (ev) => {
  const btn = ev.target.closest("button");
  if (!btn) return;
  const li = btn.closest("li");
  const id = li.dataset.id;
  const acct = overview.accounts.find((a) => a.id === id);
  if (btn.dataset.act === "switch") {
    btn.disabled = true;
    btn.textContent = "Switching…";
    await invoke("switch_account", { id });
  } else if (btn.dataset.act === "rename") {
    const name = li.querySelector(".acct-name");
    name.innerHTML = `<input type="text" value="${esc(acct.label || acct.display)}">`;
    const input = name.querySelector("input");
    input.focus();
    input.select();
    const done = async (save) => {
      if (save) await invoke("rename_account", { id, label: input.value }).catch((e) => alert(errText(e)));
      loadAccounts();
    };
    input.addEventListener("keydown", (e) => { if (e.key === "Enter") done(true); if (e.key === "Escape") done(false); });
    input.addEventListener("blur", () => done(true));
  } else if (btn.dataset.act === "remove") {
    if (!confirm(`Remove ${acct.display}? Its saved login is deleted from this computer. You can add it again later by signing in.`)) return;
    try { await invoke("remove_account", { id }); } catch (e) { alert(errText(e)); }
    loadAccounts();
  }
});

// ── add account ────────────────────────────────────────────────────────────

let addPoll = null;
let cliRunning = false;
let addStart = null; // { desktop, cli } before the flow began

async function enterAdd() {
  $("add-error").hidden = true;
  const st = await invoke("add_status").catch(() => null);
  const adding = st && st.adding;
  show($("add-intro"), !adding);
  show($("add-steps"), !!adding);
  if (adding) startAddPolling();
}

function startAddPolling() {
  clearInterval(addPoll);
  const tick = async () => {
    if (route !== "add") return;
    const st = await invoke("add_status").catch(() => null);
    if (!st) return;
    if (!st.adding) { show($("add-intro"), true); show($("add-steps"), false); clearInterval(addPoll); return; }
    const d = st.live.desktop;
    const prevDesktop = addStart && addStart.desktop;
    const dEl = $("desktop-state");
    if (d) {
      dEl.className = "status ok";
      dEl.textContent = `Signed in ✓  (account ${short(d)}${d === prevDesktop ? ", the same account as before" : ""})`;
    } else {
      dEl.className = "status pending";
      dEl.textContent = st.live.desktopProbe.token
        ? "Signed in, waiting for Claude Desktop to record which account it is…"
        : "Waiting for sign-in…";
    }
    const pr = st.live.desktopProbe;
    $("desktop-detail").textContent = d ? "" : pr.dir
      ? `Watching ${pr.dir} (sign-in token: ${pr.token ? "yes" : "no"}, cookies: ${pr.cookies ? "yes" : "no"}, account id: ${pr.account ? "yes" : "no"})`
      : "Claude Desktop's data folder was not found.";
    const c = st.live.cli;
    const cEl = $("cli-state");
    if (c.uuid && (!addStart || c.uuid !== addStart.cli)) {
      show(cEl, true);
      const mismatch = d && c.uuid !== d;
      cEl.className = "status " + (mismatch ? "warn" : "ok");
      cEl.textContent = mismatch
        ? `CLI signed in as ${c.email || short(c.uuid)}, which is a different account than Desktop. Sign in again with the same account.`
        : `CLI signed in as ${c.email || short(c.uuid)} ✓`;
    }
    $("add-finish").disabled = !(d || (c.uuid && addStart && c.uuid !== addStart.cli)) || cliRunning;
  };
  tick();
  addPoll = setInterval(tick, 2000);
}

$("add-start").addEventListener("click", async () => {
  const btn = $("add-start");
  btn.disabled = true;
  btn.textContent = "Restarting Claude…";
  $("add-error").hidden = true;
  try {
    const before = await invoke("add_status");
    addStart = { desktop: before.live.desktop, cli: before.live.cli.uuid };
    await invoke("add_begin");
    $("add-label-2").value = $("add-label").value;
    show($("add-intro"), false);
    show($("add-steps"), true);
    startAddPolling();
  } catch (e) {
    $("add-error").textContent = errText(e);
    $("add-error").hidden = false;
  } finally {
    btn.disabled = false;
    btn.textContent = "Sign Out and Restart Claude";
  }
});

$("cli-login").addEventListener("click", async () => {
  cliRunning = true;
  $("cli-output").textContent = "";
  show($("cli-output"), true);
  show($("cli-input-row"), true);
  show($("cli-cancel"), true);
  $("cli-login").disabled = true;
  $("add-finish").disabled = true;
  try {
    const live = await invoke("cli_login");
    $("cli-output").textContent += `\nSigned in as ${live.email || live.uuid || "unknown"}.\n`;
  } catch (e) {
    $("cli-output").textContent += `\n${errText(e)}\n`;
  } finally {
    cliRunning = false;
    $("cli-login").disabled = false;
    show($("cli-input-row"), false);
    show($("cli-cancel"), false);
  }
});
$("cli-cancel").addEventListener("click", () => invoke("cli_login_cancel"));
const sendCli = async () => {
  const v = $("cli-input").value;
  if (!v.trim()) return;
  $("cli-input").value = "";
  await invoke("cli_login_input", { text: v }).catch((e) => ($("cli-output").textContent += `\n${errText(e)}\n`));
};
$("cli-send").addEventListener("click", sendCli);
$("cli-input").addEventListener("keydown", (e) => { if (e.key === "Enter") sendCli(); });
listen("cli-login-output", (chunk) => {
  const out = $("cli-output");
  out.textContent += stripAnsi(chunk);
  out.scrollTop = out.scrollHeight;
});

$("add-finish").addEventListener("click", async () => {
  $("add-error").hidden = true;
  try {
    await invoke("add_finish", { label: $("add-label-2").value });
    clearInterval(addPoll);
    addStart = null;
    $("add-label").value = "";
    $("add-label-2").value = "";
    show($("cli-output"), false);
    show($("cli-state"), false);
    go("accounts");
  } catch (e) {
    $("add-error").textContent = errText(e);
    $("add-error").hidden = false;
  }
});

$("add-cancel").addEventListener("click", async () => {
  const btn = $("add-cancel");
  btn.disabled = true;
  btn.textContent = "Restoring…";
  try {
    if (cliRunning) await invoke("cli_login_cancel");
    await invoke("add_cancel");
    clearInterval(addPoll);
    addStart = null;
    go("accounts");
  } catch (e) {
    $("add-error").textContent = errText(e);
    $("add-error").hidden = false;
  } finally {
    btn.disabled = false;
    btn.textContent = "Cancel and Restore Previous";
  }
});

// ── sync ───────────────────────────────────────────────────────────────────

let syncView = null;

function rootRow(r) {
  const tr = document.createElement("tr");
  tr.innerHTML = `<td><input type="text" class="root-name" value="${esc(r.name)}" placeholder="code" spellcheck="false"></td>
    <td><input type="text" class="root-path" value="${esc(r.path)}" placeholder="/Users/me/code" spellcheck="false"></td>
    <td><button class="small-btn root-del" title="Remove folder" aria-label="Remove folder">✕</button></td>`;
  tr.querySelector(".root-del").addEventListener("click", () => tr.remove());
  return tr;
}

async function loadSync() {
  $("sync-error").hidden = true;
  try {
    syncView = await invoke("sync_settings");
    const s = syncView.settings;
    $("sync-enabled").checked = s.enabled;
    $("sync-name").value = s.deviceName;
    $("sync-pass").value = "";
    $("sync-pass").placeholder = syncView.hasPassphrase ? "Saved (type to change)" : "At least 8 characters";
    $("sync-port").value = s.port;
    $("sync-interval").value = s.intervalSecs;
    $("sync-peers").value = s.peers.join("\n");
    const body = $("roots-body");
    body.innerHTML = "";
    s.roots.forEach((r) => body.appendChild(rootRow(r)));
    renderSyncStatus(await invoke("sync_status"));
  } catch (e) {
    $("sync-error").textContent = errText(e);
    $("sync-error").hidden = false;
  }
}

function renderSyncStatus(st) {
  const lines = [];
  if (!st.enabled) lines.push(`<div><span class="dot"></span>Sync is off.</div>`);
  else {
    lines.push(`<div><span class="dot ${st.listening ? "ok" : "err"}"></span>${st.listening ? `Listening on port ${st.listening}` : "Not listening"}${st.running ? " · syncing…" : ""}</div>`);
    lines.push(`<div class="muted">Found on the network: ${st.discovered.length ? esc(st.discovered.join(", ")) : "nobody yet"}</div>`);
    for (const p of st.peers) {
      lines.push(`<div><span class="dot ${p.error ? "err" : "ok"}"></span><b>${esc(p.name)}</b> <span class="muted">${esc(p.addr)}</span> — ${p.error ? esc(p.error) : `synced at ${fmtTime(p.lastOk)}, ${p.pulled} file(s) received`}</div>`);
    }
    lines.push(`<div class="muted">Last run: ${fmtTime(st.lastRun)} · ${st.localFiles} session file(s) shared from this computer · ${st.totalPulled} received since start${st.conflicts ? ` · ${st.conflicts} conflict(s), older copies kept in sync-backups` : ""}</div>`);
  }
  if (st.lastError) lines.push(`<div class="error">${esc(st.lastError)}</div>`);
  $("sync-status").innerHTML = lines.join("");
}

$("root-add").addEventListener("click", () => $("roots-body").appendChild(rootRow({ name: "", path: "" })));

$("sync-save").addEventListener("click", async () => {
  $("sync-error").hidden = true;
  const roots = [...$("roots-body").querySelectorAll("tr")]
    .map((tr) => ({ name: tr.querySelector(".root-name").value.trim(), path: tr.querySelector(".root-path").value.trim() }))
    .filter((r) => r.name && r.path);
  const names = roots.map((r) => r.name);
  if (new Set(names).size !== names.length) {
    $("sync-error").textContent = "Each folder needs a different name.";
    $("sync-error").hidden = false;
    return;
  }
  const settings = {
    ...syncView.settings,
    enabled: $("sync-enabled").checked,
    deviceName: $("sync-name").value.trim() || syncView.settings.deviceName,
    port: parseInt($("sync-port").value, 10) || 47813,
    intervalSecs: Math.max(15, parseInt($("sync-interval").value, 10) || 60),
    peers: $("sync-peers").value.split(/[\s,]+/).map((s) => s.trim()).filter(Boolean),
    roots,
  };
  const pass = $("sync-pass").value;
  const btn = $("sync-save");
  btn.disabled = true;
  btn.textContent = "Saving…";
  try {
    await invoke("save_sync_settings", { settings, passphrase: pass ? pass : null });
  } catch (e) {
    $("sync-error").textContent = errText(e);
    $("sync-error").hidden = false;
  } finally {
    btn.disabled = false;
    btn.textContent = "Save";
    loadSync();
  }
});

$("sync-now").addEventListener("click", () => invoke("sync_now"));

// ── live updates ───────────────────────────────────────────────────────────

listen("state-changed", (ov) => {
  overview = ov;
  if (route === "accounts") renderAccounts();
});
listen("sync-status", (st) => { if (route === "sync") renderSyncStatus(st); });

go(location.hash.slice(1));
