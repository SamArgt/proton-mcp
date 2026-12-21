import assert from "node:assert/strict";
import { writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { once } from "node:events";
import { chromium } from "playwright";

const [, , url, root] = process.argv;
const token = "synthetic-dashboard-token-for-testing-only";
writeFileSync(root + "/mcp-token", token);
function status(state, updated = Math.floor(Date.now() / 1000)) {
  writeFileSync(
    root + "/index.json",
    JSON.stringify({
      state,
      sync_state: state === "indexing" ? "indexing" : "synchronized",
      updated_at: updated,
      indexed: 3,
      pending: state === "indexing" ? 2 : 0,
      header_only: state === "partial" ? 1 : 0,
      truncated: 0,
      failed: 0,
      storage: { database_bytes: 10, max_database_bytes: 100, full: false },
    }),
  );
}
status("indexing");
let phase = "idle",
  connected = false,
  offline = false;
const helper = createServer((socket) => {
  let data = "";
  socket.on("data", (chunk) => {
    data += chunk;
    if (!data.endsWith("\n")) return;
    if (offline) return socket.end();
    const { action, password, username } = JSON.parse(data);
    let ok = true;
    if (action === "login") {
      ok = username === "alice" && password === "test";
      if (ok) phase = "totp";
    } else if (action === "totp" && phase === "totp" && password === "123456") {
      phase = "mailbox_password";
    } else if (
      action === "mailbox_password" &&
      phase === "mailbox_password" &&
      password === "mail"
    ) {
      connected = true;
      phase = "idle";
    } else if (action === "cancel" || action === "logout") {
      connected = false;
      phase = "idle";
    } else if (action !== "status") ok = false;
    socket.end(
      JSON.stringify({
        ok,
        status: {
          phase,
          account: connected ? "connected" : "signed_out",
          mcp: connected,
          notice: !ok ? "rejected" : connected ? "ready" : phase,
          sync: "ended",
          provision: "waiting",
        },
      }) + "\n",
    );
  });
});
helper.listen(root + "/offline");
await once(helper, "listening");
const browser = await chromium.launch();
try {
  const page = await browser.newPage({
    permissions: ["clipboard-read", "clipboard-write"],
  });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e));
  const see = (id, text) =>
    page
      .locator("#" + id)
      .filter({ hasText: text })
      .waitFor();
  const submit = async (secret) => {
    await page.fill("#secret", secret);
    await page.click("#submit");
  };
  await page.goto(url);
  await see("account", "Signed out");
  await see("index-status", "Indexing");
  await page.fill("#username", "alice");
  await submit("bad");
  await see("info", "rejected");
  await submit("test");
  await see("secret-label", "Authenticator");
  await page.click("#cancel");
  await see("secret-label", "Proton password");
  await submit("test");
  await see("secret-label", "Authenticator");
  await page.reload();
  await see("secret-label", "Authenticator");
  assert.equal(await page.inputValue("#secret"), "");
  await submit("123456");
  await see("secret-label", "Mailbox password");
  await submit("mail");
  await see("account", "Connected");
  await page.click("#reveal-token");
  await see("reveal-token", "Hide");
  assert.equal(await page.inputValue("#mcp-token"), token);
  await page.click("#reveal-token");
  await page.click("#copy-token");
  await see("token-status", "Copied.");
  assert.equal(
    await page.evaluate(() => navigator.clipboard.readText()),
    token,
  );
  assert.equal(await page.inputValue("#mcp-token"), "");
  await page.evaluate(() =>
    Object.defineProperty(navigator, "clipboard", { value: null }),
  );
  await page.click("#copy-token");
  await see("token-status", "Clipboard unavailable");
  await page.setViewportSize({ width: 375, height: 740 });
  status("ready", 1);
  await page.reload();
  await see("index-status", "Status outdated");
  assert(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  );
  page.once("dialog", (dialog) => dialog.accept());
  await page.click("#logout");
  await see("account", "Signed out");
  offline = true;
  await page.reload();
  await see("account", "Bridge unavailable");
  offline = false;
  status("ready");
  await page.reload();
  await see("account", "Signed out");
  await see("index-status", "Synchronized");
  await see("index-coverage", "100% full-text coverage");
  status("partial");
  await page.reload();
  await see("index-status", "Synchronized");
  await see("index-coverage", "75% full-text coverage");
  await see("index-coverage", "1 headers only");
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  assert.deepEqual(errors, []);
  console.log(
    "Passed dashboard login, challenges, token, logout, mobile and recovery",
  );
} finally {
  await browser.close();
  helper.close();
}
