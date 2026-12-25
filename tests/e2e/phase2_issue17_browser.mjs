import { spawn } from "node:child_process";
import fs from "node:fs";

const [chromeBin, baseUrl, spki, userDataDir] = process.argv.slice(2);
if (!chromeBin || !baseUrl || !spki || !userDataDir) {
  console.error("missing args");
  process.exit(2);
}

fs.mkdirSync(userDataDir, { recursive: true });
const port = 19900 + Math.floor(Math.random() * 400);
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
            ws.onopen = resolve;
            ws.onerror = reject;
          });
          let nextId = 1;
          const pending = new Map();
          ws.onmessage = (ev) => {
            const msg = JSON.parse(String(ev.data));
            if (msg.id && pending.has(msg.id)) {
              const { resolve, reject } = pending.get(msg.id);
              pending.delete(msg.id);
              if (msg.error) reject(new Error(msg.error.message));
              else resolve(msg.result);
            }
          };
          return {
            ws,
            send: (method, params = {}) =>
              new Promise((resolve, reject) => {
                const id = nextId++;
                pending.set(id, { resolve, reject });
                ws.send(JSON.stringify({ id, method, params }));
              }),
          };
        }
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("failed to connect CDP");
}

async function evaluate(client, expression) {
  const res = await client.send("Runtime.evaluate", {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (res.exceptionDetails) {
    throw new Error(res.exceptionDetails.text);
  }
  return res.result?.value;
}

async function waitFor(fn, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const v = await fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`timed out waiting for ${label}`);
}

try {
  cdp = await connectCdp();
  await cdp.send("Page.enable");
  await cdp.send("Page.navigate", { url: `${baseUrl}/` });
  await waitFor(
    () => evaluate(cdp, `document.querySelector('input[type="password"]') !== null`),
    10000,
    "login input",
  );
  await evaluate(
    cdp,
    `(() => {
      const input = document.querySelector('input[type="password"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(input, "1");
      input.dispatchEvent(new Event("input", { bubbles: true }));
      document.querySelector('button[type="submit"]').click();
    })()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("node-lease-e2e") && document.body.innerText.includes("详情")`),
    10000,
    "overview node row with detail button",
  );

  // Open NodeDetailPage -> expects sys + net_if boost leases.
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.trim() === "详情").click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("提频 sys 1000ms") && document.body.innerText.includes("实时连接明细")`),
    10000,
    "detail page boost leases",
  );

  // Switch to flows sub-tab -> expects FlowSnapshot rendered!
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("实时连接明细")).click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("ESTABLISHED") && document.body.innerText.includes("mock:lan_clients")`),
    10000,
    "live flow snapshot table",
  );

  // Pause flow table -> drops conntrack detail demand while keeping sys/net_if boost and local filter!
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("暂停明细")).click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("已冻结快照") && document.body.innerText.includes("提频 sys 1000ms")`),
    10000,
    "frozen snapshot with charts still boosted",
  );
  const pausedSub = await evaluate(cdp, `window.__PILOTD_APP__.getSubscription()`);
  if (pausedSub.requests.some((r) => r.include_details)) {
    throw new Error(`expected no include_details when paused, got ${JSON.stringify(pausedSub)}`);
  }
  await evaluate(
    cdp,
    `(() => {
      const inp = document.querySelector('input[aria-label="筛选连接明细"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(inp, "SYN_SENT");
      inp.dispatchEvent(new Event("input", { bubbles: true }));
    })()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("SYN_SENT") && !document.querySelector('table tbody')?.innerText.includes("TIME_WAIT")`),
    5000,
    "filtered frozen snapshot rows",
  );

  // Switch to history mode -> releases ALL leases!
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("历史查询（不提频）")).click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("当前无活跃提频租约")`),
    10000,
    "zero leases in history mode",
  );
  console.log("phase2_issue17 browser PASS");
} finally {
  cdp?.ws?.close();
  chrome.kill("SIGTERM");
}
