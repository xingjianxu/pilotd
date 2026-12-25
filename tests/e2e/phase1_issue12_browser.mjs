import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const [chromeBin, baseUrl, spki, userDataDir, isoDir, agentBin, udsAgentCfg, tlsAgentCfg, udsTokPath, tlsTokPath] =
  process.argv.slice(2);

if (
  !chromeBin ||
  !baseUrl ||
  !spki ||
  !userDataDir ||
  !isoDir ||
  !agentBin ||
  !udsAgentCfg ||
  !tlsAgentCfg ||
  !udsTokPath ||
  !tlsTokPath
) {
  console.error("missing arguments for phase1_issue12_browser.mjs");
  process.exit(2);
}

fs.mkdirSync(userDataDir, { recursive: true });
const port = 19722 + Math.floor(Math.random() * 500);
const chrome = spawn(
  chromeBin,
  [
    "--headless=new",
    "--no-sandbox",
    "--disable-gpu",
    "--disable-dev-shm-usage",
    "--window-size=1440,900",
    `--remote-debugging-port=${port}`,
    `--user-data-dir=${userDataDir}`,
    `--ignore-certificate-errors-spki-list=${spki}`,
    "about:blank",
  ],
  { stdio: ["ignore", "ignore", "pipe"] },
);

let cdp;
let udsAgent = null;
let tlsAgent = null;

function stopProc(p) {
  if (p && !p.killed && p.exitCode === null) {
    p.kill("SIGTERM");
  }
}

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
      // retry
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("timed out waiting for Chromium CDP");
}

let msgId = 0;
function sendCdp(ws, method, params = {}) {
  const id = ++msgId;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`CDP timeout: ${method}`)), 20000);
    const onMsg = (ev) => {
      const data = JSON.parse(String(ev.data));
      if (data.id === id) {
        clearTimeout(timer);
        ws.removeEventListener("message", onMsg);
        if (data.error) reject(new Error(`CDP error ${method}: ${JSON.stringify(data.error)}`));
        else resolve(data.result);
      }
    };
    ws.addEventListener("message", onMsg);
    ws.send(JSON.stringify({ id, method, params }));
  });
}

async function evaluate(ws, expression) {
  const res = await sendCdp(ws, "Runtime.evaluate", {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (res?.exceptionDetails) {
    throw new Error(`page eval error: ${JSON.stringify(res.exceptionDetails)}`);
  }
  return res?.result?.value;
}

async function waitFor(fn, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  let lastErr;
  while (Date.now() < deadline) {
    try {
      const val = await fn();
      if (val) return val;
    } catch (e) {
      lastErr = e;
    }
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error(`timed out waiting for ${label}${lastErr ? `: ${lastErr}` : ""}`);
}

try {
  cdp = await connectCdp();
  await sendCdp(cdp, "Page.enable");
  await sendCdp(cdp, "Runtime.enable");
  await sendCdp(cdp, "Page.navigate", { url: `${baseUrl}/` });

  // 1. Wait for React Login page to mount and verify no forced password change reminder
  await waitFor(
    () => evaluate(cdp, `Boolean(document.querySelector('input[type="password"]'))`),
    15000,
    "login page",
  );
  const loginText = await evaluate(cdp, `document.body.innerText`);
  if (loginText.includes("修改密码") || loginText.toLowerCase().includes("change password")) {
    throw new Error("unexpected password change reminder on login page");
  }

  // 2. Log in via real UI with fixed password "1"
  await evaluate(
    cdp,
    `(() => {
      const input = document.querySelector('input[type="password"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(input, "1");
      input.dispatchEvent(new Event("input", { bubbles: true }));
      const btn = Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("登录"));
      btn.click();
    })()`,
  );

  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("多节点对比总览")`),
    10000,
    "overview page after login",
  );

  // 3. Switch to Token management tab and issue tokens for UDS local & TLS remote agents via UI
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("节点 Token")).click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("签发节点 Token")`),
    5000,
    "tokens page",
  );

  async function issueViaUi(nodeId, label) {
    const prevTok = await evaluate(
      cdp,
      `document.querySelector('[data-testid="issued-token-plaintext"]')?.textContent ?? ""`,
    );
    await evaluate(
      cdp,
      `(() => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
        const nInput = document.querySelector('input[aria-label="节点 ID"]');
        const lInput = document.querySelector('input[aria-label="备注"]');
        setter.call(nInput, ${JSON.stringify(nodeId)});
        nInput.dispatchEvent(new Event("input", { bubbles: true }));
        setter.call(lInput, ${JSON.stringify(label)});
        lInput.dispatchEvent(new Event("input", { bubbles: true }));
        const btn = Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("签发 Token"));
        btn.click();
      })()`,
    );
    return waitFor(async () => {
      const tok = await evaluate(
        cdp,
        `document.querySelector('[data-testid="issued-token-plaintext"]')?.textContent?.trim() ?? ""`,
      );
      return tok && tok !== prevTok && tok.startsWith("plt_") ? tok : null;
    }, 8000, `issued token for ${nodeId}`);
  }

  const udsTok = await issueViaUi("node-uds-local", "local-uds");
  const tlsTok = await issueViaUi("node-tls-remote", "remote-tls");
  fs.writeFileSync(udsTokPath, `${udsTok}\n`, { mode: 0o600 });
  fs.writeFileSync(tlsTokPath, `${tlsTok}\n`, { mode: 0o600 });

  // 4. Start both UDS and remote TLS 1.3 agents
  const udsLog = fs.openSync(path.join(isoDir, "agent-uds.log"), "w");
  const tlsLog = fs.openSync(path.join(isoDir, "agent-tls.log"), "w");
  udsAgent = spawn(agentBin, ["--config", udsAgentCfg], { stdio: ["ignore", udsLog, udsLog] });
  tlsAgent = spawn(agentBin, ["--config", tlsAgentCfg], { stdio: ["ignore", tlsLog, tlsLog] });

  // 5. Switch back to Overview tab and wait for BOTH nodes online with live CPU/SoftIRQ/Mem/NetIf & uPlot canvases
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("多节点总览")).click()`,
  );

  const liveState = await waitFor(async () => {
    const st = await evaluate(
      cdp,
      `(() => {
        const app = window.__PILOTD_APP__?.getOverviewState();
        const wsState = window.__PILOTD_APP__?.getWsState();
        const canvases = document.querySelectorAll("canvas").length;
        return { app, wsState, canvases, text: document.body.innerText };
      })()`,
    );
    if (!st?.app || st.wsState !== "connected" || st.canvases < 2) return null;
    const n1 = st.app.nodes.find((n) => n.node_id === "node-uds-local");
    const n2 = st.app.nodes.find((n) => n.node_id === "node-tls-remote");
    if (!n1 || !n2 || !n1.online || !n2.online) return null;
    const ready = (n) =>
      n.cpu_utilization.quality === "ok" &&
      n.cpu_utilization.value !== null &&
      n.softirq_pct.quality === "ok" &&
      n.mem_used_pct.quality === "ok" &&
      n.primary_net_if &&
      n.primary_net_if.rx_bytes_per_sec.quality === "ok" &&
      n.acked_seq >= 1;
    return ready(n1) && ready(n2) ? st : null;
  }, 20000, "both UDS and TLS agents live on overview");

  if (!liveState.text.includes("node-uds-local") || !liveState.text.includes("node-tls-remote")) {
    throw new Error("expected both node IDs rendered in overview DOM");
  }

  // 6. Stop UDS agent -> verify node transitions to offline while keeping snapshot & showing age
  stopProc(udsAgent);
  await waitFor(async () => {
    const st = await evaluate(
      cdp,
      `({ app: window.__PILOTD_APP__?.getOverviewState(), text: document.body.innerText })`,
    );
    const n1 = st?.app?.nodes?.find((n) => n.node_id === "node-uds-local");
    return n1 && !n1.online && n1.last_sample_at_ms !== null && st.text.includes("离线") && st.text.includes("历史快照")
      ? st
      : null;
  }, 10000, "UDS agent offline transition");

  // 7. Reconnect WebSocket -> verify snapshotCount increments and timestamps are strictly increasing & deduped
  const beforeSnapCount = await evaluate(cdp, `window.__PILOTD_APP__.getOverviewState().snapshotCount`);
  await evaluate(cdp, `window.__PILOTD_APP__.reconnectWs()`);
  const afterReconnect = await waitFor(async () => {
    const st = await evaluate(
      cdp,
      `({ app: window.__PILOTD_APP__?.getOverviewState(), wsState: window.__PILOTD_APP__?.getWsState() })`,
    );
    return st?.wsState === "connected" && st?.app?.snapshotCount > beforeSnapCount ? st : null;
  }, 10000, "WebSocket reconnect snapshot");

  for (const [nid, ser] of Object.entries(afterReconnect.app.seriesByNode)) {
    for (const key of ["cpu", "softirq", "net_rx", "net_tx"]) {
      const arr = ser[key] || [];
      for (let i = 1; i < arr.length; i++) {
        if (arr[i].ts_ms <= arr[i - 1].ts_ms) {
          throw new Error(`non-monotonic or duplicate timestamp in ${nid}.${key}: ${arr[i - 1].ts_ms} >= ${arr[i].ts_ms}`);
        }
      }
    }
  }

  // 8. Revoke TLS agent token via UI -> verify TLS agent stream closes and transitions to offline
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("节点 Token")).click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("node-tls-remote")`),
    5000,
    "TLS token row visible",
  );
  await evaluate(
    cdp,
    `(() => {
      const rows = Array.from(document.querySelectorAll("tr"));
      const row = rows.find((r) => r.innerText.includes("node-tls-remote"));
      if (!row) throw new Error("TLS token row missing");
      const btn = Array.from(row.querySelectorAll("button")).find((b) => b.textContent.includes("吊销"));
      btn.click();
    })()`,
  );
  await waitFor(
    () =>
      evaluate(
        cdp,
        `Array.from(document.querySelectorAll("tr")).some((r) => r.innerText.includes("node-tls-remote") && r.innerText.includes("revoked"))`,
      ),
    8000,
    "TLS token marked revoked",
  );

  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("多节点总览")).click()`,
  );
  await waitFor(async () => {
    const st = await evaluate(cdp, `window.__PILOTD_APP__?.getOverviewState()`);
    const n2 = st?.nodes?.find((n) => n.node_id === "node-tls-remote");
    return n2 && !n2.online ? n2 : null;
  }, 10000, "TLS agent offline after token revocation");

  // 9. Verify dark/light theme switch updates mtone CSS tokens cleanly
  const lightBg = await evaluate(cdp, `getComputedStyle(document.querySelector(".app-shell")).getPropertyValue("--mt-bg").trim()`);
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("深色")).click()`,
  );
  const darkBg = await waitFor(async () => {
    const bg = await evaluate(cdp, `getComputedStyle(document.querySelector(".app-shell")).getPropertyValue("--mt-bg").trim()`);
    return bg && bg !== lightBg ? bg : null;
  }, 3000, "dark theme token switch");

  // Capture a screenshot for visual audit into isolated dir
  const shot = await sendCdp(cdp, "Page.captureScreenshot", { format: "png" });
  fs.writeFileSync(path.join(isoDir, "overview-e2e.png"), Buffer.from(shot.data, "base64"));

  console.log(
    JSON.stringify({
      ok: true,
      uds_node_cpu: liveState.app.nodes.find((n) => n.node_id === "node-uds-local").cpu_utilization,
      tls_node_cpu: liveState.app.nodes.find((n) => n.node_id === "node-tls-remote").cpu_utilization,
      reconnect_snapshots: afterReconnect.app.snapshotCount,
      lightBg,
      darkBg,
    }),
  );
} finally {
  stopProc(udsAgent);
  stopProc(tlsAgent);
  if (cdp) cdp.close();
  chrome.kill("SIGTERM");
}
