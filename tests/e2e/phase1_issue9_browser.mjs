import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const [chromeBin, baseUrl, spki, userDataDir, secretsOut] = process.argv.slice(2);
if (!chromeBin || !baseUrl || !spki || !userDataDir || !secretsOut) {
  console.error("usage: node phase1_issue9_browser.mjs <chrome> <baseUrl> <spki> <userDataDir> <secretsOut>");
  process.exit(2);
}

fs.mkdirSync(userDataDir, { recursive: true });
const port = 19222 + Math.floor(Math.random() * 500);
const chrome = spawn(
  chromeBin,
  [
    "--headless=new",
    "--no-sandbox",
    "--disable-gpu",
    "--disable-dev-shm-usage",
    `--remote-debugging-port=${port}`,
    `--user-data-dir=${userDataDir}`,
    `--ignore-certificate-errors-spki-list=${spki}`,
    "about:blank",
  ],
  { stdio: ["ignore", "ignore", "pipe"] },
);

let cdp;
async function connectCdp() {
  for (let i = 0; i < 60; i++) {
    try {
      const res = await fetch(`http://127.0.0.1:${port}/json/list`);
      if (res.ok) {
        const targets = await res.json();
        const page = targets.find((t) => t.type === "page") ?? targets[0];
        if (page?.webSocketDebuggerUrl) {
          const ws = new WebSocket(page.webSocketDebuggerUrl);
          await new Promise((resolve, reject) => {
            ws.addEventListener("open", resolve, { once: true });
            ws.addEventListener("error", reject, { once: true });
          });
          return ws;
        }
      }
    } catch {
      // retry until Chromium opens debug port
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("timed out waiting for Chromium CDP");
}

let msgId = 0;
async function evaluate(ws, expression) {
  const id = ++msgId;
  const payload = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("CDP eval timeout")), 15000);
    const onMsg = (ev) => {
      const data = JSON.parse(String(ev.data));
      if (data.id === id) {
        clearTimeout(timer);
        ws.removeEventListener("message", onMsg);
        resolve(data);
      }
    };
    ws.addEventListener("message", onMsg);
    ws.send(
      JSON.stringify({
        id,
        method: "Runtime.evaluate",
        params: { expression, awaitPromise: true, returnByValue: true },
      }),
    );
  });
  if (payload.result?.exceptionDetails) {
    throw new Error(`page eval error: ${JSON.stringify(payload.result.exceptionDetails)}`);
  }
  return payload.result?.result?.value;
}

async function navigate(ws, url) {
  const id = ++msgId;
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("CDP navigate timeout")), 15000);
    const onMsg = (ev) => {
      const data = JSON.parse(String(ev.data));
      if (data.id === id) {
        clearTimeout(timer);
        ws.removeEventListener("message", onMsg);
        resolve();
      }
    };
    ws.addEventListener("message", onMsg);
    ws.send(JSON.stringify({ id, method: "Page.navigate", params: { url } }));
  });
  for (let i = 0; i < 40; i++) {
    const ready = await evaluate(ws, "document.readyState === 'complete' && location.href.startsWith('https://')");
    if (ready) return;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("page failed to load HTTPS origin");
}

try {
  cdp = await connectCdp();
  await navigate(cdp, `${baseUrl}/`);
  const res = await evaluate(
    cdp,
    `(async () => {
      const pageText = document.body.innerText.toLowerCase();
      if (pageText.includes("change password") || pageText.includes("修改密码")) {
        throw new Error("unexpected password change reminder on landing page");
      }
      const loginResp = await fetch("/api/v1/auth/login", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ password: "1" }),
      });
      if (loginResp.status !== 200) throw new Error("login failed: " + loginResp.status);
      const loginData = await loginResp.json();
      const docCookie = document.cookie;
      if (docCookie.includes("pilotd_session")) {
        throw new Error("HttpOnly cookie leaked into document.cookie");
      }

      const sessResp = await fetch("/api/v1/auth/session");
      if (sessResp.status !== 200) throw new Error("session check failed: " + sessResp.status);

      const noCsrf = await fetch("/api/v1/tokens", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ node_id: "browser-node", label: "should-fail" }),
      });
      if (noCsrf.status !== 403) throw new Error("expected 403 without CSRF, got " + noCsrf.status);

      const tokResp = await fetch("/api/v1/tokens", {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-csrf-token": loginData.csrf_token,
        },
        body: JSON.stringify({ node_id: "browser-node", label: "browser-ok" }),
      });
      if (tokResp.status !== 201) throw new Error("expected 201 with CSRF, got " + tokResp.status);
      const tokData = await tokResp.json();

      const wsUrl = location.origin.replace(/^https:/, "wss:") + "/api/v1/ws";
      const wsOutcome = await new Promise((resolve, reject) => {
        const ws = new WebSocket(wsUrl);
        const timer = setTimeout(() => reject(new Error("ws timeout")), 5000);
        let pong = null;
        ws.onopen = () => ws.send("ping:browser");
        ws.onmessage = async (ev) => {
          pong = ev.data;
          const out = await fetch("/api/v1/auth/logout", {
            method: "POST",
            headers: { "x-csrf-token": loginData.csrf_token },
          });
          if (out.status !== 200) {
            clearTimeout(timer);
            reject(new Error("logout failed: " + out.status));
          }
        };
        ws.onclose = () => {
          clearTimeout(timer);
          resolve({ pong, closedAfterLogout: true });
        };
        ws.onerror = () => {
          clearTimeout(timer);
          reject(new Error("ws error"));
        };
      });

      const afterLogout = await fetch("/api/v1/auth/session");
      if (afterLogout.status !== 401) {
        throw new Error("expected 401 after logout, got " + afterLogout.status);
      }

      return {
        wsOutcome,
        csrf: loginData.csrf_token,
        issuedToken: tokData.token,
        httpOnlyVerified: true,
      };
    })()`,
  );

  if (res.wsOutcome.pong !== "pong:browser" || !res.wsOutcome.closedAfterLogout || !res.httpOnlyVerified) {
    throw new Error(`unexpected browser result: ${JSON.stringify(res)}`);
  }
  fs.writeFileSync(
    path.resolve(secretsOut),
    JSON.stringify({ csrf: res.csrf, token: res.issuedToken }),
    { mode: 0o600 },
  );
  console.log("chromium browser auth/csrf/wss/logout PASS");
} finally {
  if (cdp) cdp.close();
  chrome.kill("SIGTERM");
}
