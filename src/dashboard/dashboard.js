"use strict";
const configuredMcpUrl = "{{mcp_url}}";
const el = (id) => document.getElementById(id);
const accountLabels = {
  signed_out: "Signed out",
  locked: "Locked",
  connected: "Connected",
  existing: "Signed in · setup needed",
  unavailable: "Bridge unavailable",
  conflict: "Account needs attention",
};
const messages = {
  ready: "Your mailbox is connected.",
  signed_out: "Sign in through this self-hosted dashboard.",
  verifying: "Waiting for Proton Mail Bridge…",
  totp: "Enter your authenticator code.",
  mailbox_password: "Enter your separate mailbox password.",
  logout: "Signing out…",
  existing:
    "A single account is already signed in to this Bridge volume. Use it for this deployment?",
  locked:
    "The account is locked in Bridge. Dashboard recovery is currently unavailable.",
  rejected: "Bridge rejected the sign-in. Check your credentials and retry.",
  paid: "Proton Mail Bridge requires an eligible paid account.",
  unsupported:
    "This sign-in challenge is currently unsupported. The dashboard supports authenticator codes and mailbox passwords.",
  conflict:
    "The Bridge account differs from the saved mailbox, or multiple accounts exist. Check the Bridge volume.",
  pin: "The public certificate changed. Follow certificate recovery in the deployment guide.",
  settings:
    "Bridge could not publish mailbox settings. A usable address and IMAP STARTTLS are required.",
  provisioning: "Preparing the MCP mailbox…",
  offline: "Bridge is unavailable. Status will refresh automatically.",
  busy: "An account operation is already in progress.",
  expired: "Sign-in expired. Start again.",
};
let phase = "",
  pending = false,
  revision = 0;
function render(s) {
  const next = s.phase;
  if (phase !== next) el("secret").value = "";
  phase = next;
  el("account").textContent = accountLabels[s.account] || "Unknown";
  el("account").dataset.tone =
    {
      connected: "success",
      existing: "warning",
      locked: "warning",
      conflict: "danger",
      unavailable: "warning",
    }[s.account] || "neutral";
  el("mcp").textContent =
    s.account === "unavailable"
      ? "Unknown"
      : s.mcp
        ? "Reachable"
        : s.provision === "waiting"
          ? "Waiting for setup"
          : "Unreachable";
  el("mcp").dataset.tone =
    s.account === "unavailable"
      ? "neutral"
      : s.mcp
        ? "success"
        : s.provision === "waiting"
          ? "warning"
          : "danger";
  const sync =
    s.sync === "active"
      ? s.progress == null
        ? "Syncing"
        : Math.round(s.progress * 100) + "%"
      : s.sync === "ended"
        ? "Sync ended"
        : "Unknown";
  el("sync").textContent =
    sync +
    (s.updated ? " · " + new Date(s.updated * 1000).toLocaleTimeString() : "");
  el("sync").dataset.tone = s.sync === "active" ? "info" : "neutral";
  el("info").textContent = messages[s.notice] || messages[next] || "";
  el("info").dataset.tone =
    s.notice === "ready"
      ? "success"
      : ["rejected", "conflict", "pin", "settings"].includes(s.notice)
        ? "danger"
        : ["offline", "locked", "expired", "unsupported"].includes(s.notice)
          ? "warning"
          : "neutral";
  const challenge = ["totp", "mailbox_password"].includes(next);
  const login = next === "idle" && s.account === "signed_out";
  el("login").hidden = !(login || challenge);
  el("user-label").hidden = !login;
  el("username").required = login;
  el("secret-label").textContent =
    next === "totp"
      ? "Authenticator code"
      : next === "mailbox_password"
        ? "Mailbox password"
        : "Proton password";
  el("secret").autocomplete =
    next === "totp" ? "one-time-code" : "current-password";
  el("submit").textContent = challenge ? "Continue" : "Connect Proton Mail";
  el("adopt").hidden = s.account !== "existing" || next !== "idle";
  el("cancel").hidden = !challenge;
  el("logout").hidden = s.account !== "connected" || next !== "idle";
}
function offline() {
  render({ account: "unavailable", phase: "offline", notice: "offline" });
}
async function refresh() {
  if (document.hidden || pending) return;
  const generation = ++revision;
  try {
    const response = await fetch("/api/status", { cache: "no-store" });
    if (!response.ok) throw Error();
    const status = await response.json();
    if (generation === revision) render(status);
  } catch {
    if (generation === revision) offline();
  }
}
async function submit(data) {
  if (pending) return;
  pending = true;
  ++revision;
  document
    .querySelectorAll("#login button, section .actions button")
    .forEach((button) => (button.disabled = true));
  try {
    const response = await fetch("/api/account", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(data),
    });
    if (!response.ok && response.status !== 409) throw Error();
    render(await response.json());
  } catch {
    offline();
  } finally {
    pending = false;
    document
      .querySelectorAll("#login button, section .actions button")
      .forEach((button) => (button.disabled = false));
  }
}
el("login").addEventListener("submit", (event) => {
  event.preventDefault();
  const data = {
    action: phase === "idle" ? "login" : phase,
    password: el("secret").value,
  };
  el("secret").value = "";
  if (data.action === "login") data.username = el("username").value.trim();
  submit(data);
});
el("logout").onclick = () => {
  if (confirm("Sign out of Proton? Mail tools will lose mailbox access."))
    submit({ action: "logout" });
};
el("cancel").onclick = () => submit({ action: "cancel" });
el("adopt").onclick = () => submit({ action: "adopt" });
refresh();
setInterval(refresh, Number("{{poll_interval_ms}}"));
document.addEventListener("visibilitychange", refresh);

let tokenPending = false,
  tokenRevision = 0,
  tokenController;
function clearToken() {
  ++tokenRevision;
  tokenController?.abort();
  tokenController = undefined;
  tokenPending = false;
  el("mcp-token").value = "";
  el("reveal-token").textContent = "Reveal";
  el("reveal-token").setAttribute("aria-pressed", "false");
  el("token-status").textContent = "";
  el("reveal-token").disabled = el("copy-token").disabled = false;
}
async function fetchToken(signal) {
  const response = await fetch("/api/token", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: "{}",
    cache: "no-store",
    signal,
  });
  if (!response.ok) throw Error("unavailable");
  const data = await response.json();
  if (typeof data.token !== "string" || !data.token) throw Error("unavailable");
  return data.token;
}
async function useToken(copy) {
  if (tokenPending) return;
  if (!copy && el("mcp-token").value !== "") {
    clearToken();
    return;
  }
  if (copy && !navigator.clipboard?.writeText) {
    el("token-status").textContent =
      "Clipboard unavailable. Reveal the token and copy it manually.";
    return;
  }
  tokenPending = true;
  const generation = ++tokenRevision;
  tokenController = new AbortController();
  el("reveal-token").disabled = el("copy-token").disabled = true;
  el("token-status").textContent = copy ? "Copying…" : "Loading…";
  let unavailable = false;
  const secret = fetchToken(tokenController.signal)
    .catch(() => {
      unavailable = true;
      throw Error("unavailable");
    })
    .then((value) => {
      if (generation !== tokenRevision) throw Error("cancelled");
      return value;
    });
  // ClipboardItem keeps the write inside the click gesture in browsers that
  // require user activation even when the token arrives asynchronously.
  try {
    if (copy) {
      if (navigator.clipboard.write && window.ClipboardItem) {
        const content = secret.then(
          (value) => new Blob([value], { type: "text/plain" }),
        );
        content.catch(() => {});
        await navigator.clipboard.write([
          new ClipboardItem({
            "text/plain": content,
          }),
        ]);
      } else {
        await navigator.clipboard.writeText(await secret);
      }
      if (generation === tokenRevision)
        el("token-status").textContent = "Copied.";
    } else {
      const value = await secret;
      if (generation !== tokenRevision) return;
      el("mcp-token").value = value;
      el("reveal-token").textContent = "Hide";
      el("reveal-token").setAttribute("aria-pressed", "true");
      el("token-status").textContent = "";
    }
  } catch {
    if (generation === tokenRevision) {
      el("token-status").textContent =
        copy && !unavailable
          ? "Could not copy. Reveal the token and copy it manually."
          : "MCP token unavailable. Check that the MCP service has started, then retry.";
    }
  } finally {
    // A clipboard permission rejection can happen before the request settles.
    secret.catch(() => {});
    if (generation === tokenRevision) {
      tokenController.abort();
      tokenController = undefined;
      tokenPending = false;
      el("reveal-token").disabled = el("copy-token").disabled = false;
    }
  }
}
el("reveal-token").onclick = () => useToken(false);
el("copy-token").onclick = () => useToken(true);
el("connection").addEventListener("toggle", () => {
  if (!el("connection").open) clearToken();
});
el("client-nav").addEventListener("click", () => {
  el("connection").open = true;
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) clearToken();
});
window.addEventListener("pagehide", clearToken);

function connectionHelp() {
  clearToken();
  const mode = el("connection").dataset.mode;
  const direct = el("route").value === "direct";
  el("token-controls").hidden = mode !== "static-token";
  if (direct && mode === "static-token") {
    el("client-help").textContent =
      "Use " + configuredMcpUrl + ". Copy the MCP token into your client’s bearer-token setting.";
  } else if (direct) {
    el("client-help").textContent =
      mode === "oauth"
        ? "Use " + configuredMcpUrl + ". Complete OAuth as the mailbox owner."
        : "Use " + configuredMcpUrl + ". Choose no authentication.";
  } else {
    el("client-help").textContent =
      "In the hosted client, select your configured tunnel and choose " +
      (mode === "oauth"
        ? "OAuth. Sign in as the mailbox owner."
        : "No authentication.") +
      (mode === "static-token"
        ? " The tunnel client supplies the local MCP authorization header."
        : "");
  }
}
el("route").onchange = connectionHelp;
connectionHelp();
function formatBytes(bytes) {
  if (bytes < 1024) return bytes + " B";
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return value.toLocaleString(undefined, { maximumFractionDigits: 1 }) + " " + units[unit];
}
async function refreshIndex() {
  const node = el("index-status");
  const coverage = el("index-coverage");
  const storage = el("index-storage");
  const help = el("index-storage-help");
  try {
    const response = await fetch("/api/index", { cache: "no-store" });
    if (!response.ok) throw Error();
    const status = await response.json();
    const labels = {
      synchronized: "Synchronized",
      indexing: "Indexing",
      degraded: "Needs attention",
      stale: "Status outdated",
      storage_full: "Index storage full",
    };
    node.textContent = labels[status.sync_state] || "Unknown";
    const total = status.indexed + status.header_only + status.failed + status.pending;
    const complete = status.indexed - status.truncated;
    // Never round partial coverage up to 100%.
    const ratio = total ? Math.floor(10000 * complete / total) / 100 : null;
    const summary = total ? ratio + "% full-text coverage" : "No messages indexed";
    coverage.textContent = (status.state === "stale" ? "Last reported: " : "") +
      summary + " · " + complete + " complete · " + status.header_only + " headers only · " +
      status.truncated + " truncated · " + status.failed + " failed · " + status.pending + " pending";
    coverage.hidden = false;
    const usage = status.storage;
    const percent = Math.round(100 * usage.database_bytes / usage.max_database_bytes);
    storage.textContent = (status.state === "stale" ? "Last reported storage: " : "Index storage: ") +
      formatBytes(usage.database_bytes) + " / " + formatBytes(usage.max_database_bytes) + " limit (" + percent + "%).";
    storage.hidden = false;
    help.hidden = !usage.full;
    help.textContent = usage.full
      ? (status.state === "stale" ? "Last reported: storage full. " : "") +
        "The index reached its storage limit or the disk is full. Increase index.max_database_bytes in your configuration or free disk space, then restart MCP. No rebuild is required."
      : "";
  } catch {
    node.textContent = "Unavailable";
    coverage.hidden = storage.hidden = help.hidden = true;
  }
}
refreshIndex();
setInterval(refreshIndex, Number("{{poll_interval_ms}}"));
