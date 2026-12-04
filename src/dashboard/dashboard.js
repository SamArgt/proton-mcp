"use strict";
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
  settings: "Bridge could not publish mailbox settings. A usable address and IMAP STARTTLS are required.",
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
  el("mcp").textContent =
    s.account === "unavailable"
      ? "Unknown"
      : s.mcp
        ? "Reachable"
        : s.provision === "waiting"
          ? "Waiting for setup"
          : "Unreachable";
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
  el("info").textContent = messages[s.notice] || messages[next] || "";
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
    .querySelectorAll("button")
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
      .querySelectorAll("button")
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
setInterval(refresh, 3000);
document.addEventListener("visibilitychange", refresh);

function connectionHelp() {
  const mode = el("connection").dataset.mode;
  const direct = el("route").value === "direct";
  const command = el("client-command");
  command.hidden = true;
  if (direct && mode === "static-token") {
    el("client-help").textContent =
      "On the Docker host, give Codex the generated MCP token and register the endpoint.";
    command.textContent =
      'export PROTON_MCP_TOKEN="$(docker compose exec -T proton-mcp cat /etc/proton-mcp/mcp-token)"\ncodex mcp add proton --url http://127.0.0.1:8765/mcp --bearer-token-env-var PROTON_MCP_TOKEN';
    command.hidden = false;
  } else if (direct) {
    el("client-help").textContent =
      mode === "oauth"
        ? "Register your configured public MCP URL and complete OAuth as the mailbox owner."
        : "Use http://127.0.0.1:8765/mcp on the Docker host, or the configured private proxy URL. Choose no authentication.";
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
