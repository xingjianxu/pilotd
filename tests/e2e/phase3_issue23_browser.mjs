import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const [chromeBin, baseUrl, spki, userDataDir, expectedNatPort, expectedOrigIp] =
  process.argv.slice(2);
if (!chromeBin || !baseUrl || !spki || !userDataDir || !expectedNatPort || !expectedOrigIp) {
  console.error("usage: phase3_issue23_browser.mjs <chrome> <url> <spki> <profile> <natPort> <origIp>");
  process.exit(2);
}

const consoleErrors = [];

async function launchBrowser(profileDir, port) {
  fs.mkdirSync(profileDir, { recursive: true });
  const proc = spawn(
    chromeBin,
    [
      "--headless=new",
      "--no-sandbox",
      "--disable-gpu",
      "--disable-dev-shm-usage",
      "--window-size=1440,900",
      `--remote-debugging-port=${port}`,
      `--user-data-dir=${profileDir}`,
      `--ignore-certificate-errors-spki-list=${spki}`,
      "about:blank",
    ],
    { stdio: ["ignore", "ignore", "pipe"] },
  );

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
            if (msg.method === "Runtime.consoleAPICalled" && msg.params?.type === "error") {
              consoleErrors.push(msg.params.args?.map((a) => a.value ?? a.description).join(" "));
            }
            if (msg.id && pending.has(msg.id)) {
              const { resolve, reject } = pending.get(msg.id);
              pending.delete(msg.id);
              if (msg.error) reject(new Error(msg.error.message));
              else resolve(msg.result);
            }
          };
          const cdp = {
            ws,
            send: (method, params = {}) =>
              new Promise((resolve, reject) => {
                const id = nextId++;
                pending.set(id, { resolve, reject });
                ws.send(JSON.stringify({ id, method, params }));
              }),
          };
          await cdp.send("Page.enable");
          await cdp.send("Runtime.enable");
          return { proc, cdp };
        }
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 100));
  }
  proc.kill("SIGTERM");
  throw new Error(`chrome on port ${port} failed to start`);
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

async function loginAndOpenFlows(cdp, nodeId) {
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
  await openFlowsTabForNode(cdp, nodeId);
}

async function openFlowsTabForNode(cdp, nodeId) {
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("${nodeId}")`),
    10000,
    `overview row ${nodeId}`,
  );
  await evaluate(
    cdp,
    `(() => {
      const row = Array.from(document.querySelectorAll("tr")).find(r => r.innerText.includes("${nodeId}"));
      const btn = row?.querySelector("button");
      if (btn) btn.click();
    })()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("实时连接明细")`),
    10000,
    "detail page button",
  );
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("实时连接明细"))?.click()`,
  );
}

const p1 = 20450 + Math.floor(Math.random() * 200);
const p2 = p1 + 250;
let b1;
let b2;
try {
  b1 = await launchBrowser(path.join(userDataDir, "b1"), p1);
  b2 = await launchBrowser(path.join(userDataDir, "b2"), p2);

  await loginAndOpenFlows(b1.cdp, "node-flow-priv");
  await loginAndOpenFlows(b2.cdp, "node-flow-priv");

  // Both visible browsers should coalesce onto the same conntrack detail lease (x2)!
  await waitFor(
    () =>
      evaluate(
        b1.cdp,
        `document.body.innerText.includes("ctnetlink:all") && document.body.innerText.includes("ESTABLISHED") && document.body.innerText.includes("DNAT") && document.body.innerText.includes("${expectedNatPort}") && document.body.innerText.includes("(x2 · 明细)")`,
      ),
    12000,
    "b1 real ctnetlink NAT flow with x2 lease",
  );
  await waitFor(
    () =>
      evaluate(
        b2.cdp,
        `document.body.innerText.includes("ctnetlink:all") && document.body.innerText.includes("DNAT") && document.body.innerText.includes("${expectedOrigIp}") && document.body.innerText.includes("(x2 · 明细)")`,
      ),
    12000,
    "b2 real ctnetlink NAT flow with x2 lease",
  );

  // Filter NAT traffic on Browser 1 and verify DNAT mapping remains visible.
  await evaluate(
    b1.cdp,
    `(() => {
      const inp = document.querySelector('input[aria-label="筛选连接明细"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(inp, "dnat");
      inp.dispatchEvent(new Event("input", { bubbles: true }));
    })()`,
  );
  await waitFor(
    () =>
      evaluate(
        b1.cdp,
        `document.body.innerText.includes("DNAT") && document.body.innerText.includes("${expectedNatPort}")`,
      ),
    5000,
    "b1 filtered DNAT row",
  );

  // Pause Browser 1 -> freezes table locally while keeping sys boost and dropping conntrack count to x1.
  await evaluate(
    b1.cdp,
    `Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("暂停明细"))?.click()`,
  );
  await waitFor(
    () =>
      evaluate(
        b1.cdp,
        `document.body.innerText.includes("已冻结快照") && document.body.innerText.includes("提频 sys 1000ms") && document.body.innerText.includes("提频 conntrack 1000ms (x1 · 明细)")`,
      ),
    8000,
    "b1 paused freeze while b2 retains x1 detail lease",
  );

  // Close Browser 2 -> last detail subscriber leaves, conntrack lease released!
  b2.cdp.ws.close();
  b2.proc.kill("SIGTERM");
  b2 = null;

  await waitFor(
    () =>
      evaluate(
        b1.cdp,
        `!document.body.innerText.includes("提频 conntrack") && document.body.innerText.includes("提频 sys 1000ms") && document.body.innerText.includes("已冻结快照")`,
      ),
    8000,
    "conntrack lease released after last subscriber closed while b1 stays frozen and sys boosted",
  );

  // Verify unauthorized node denies detail lease.
  await evaluate(
    b1.cdp,
    `Array.from(document.querySelectorAll("button")).find(b => b.textContent.includes("返回总览"))?.click()`,
  );
  await openFlowsTabForNode(b1.cdp, "node-flow-unauth");
  await waitFor(
    () =>
      evaluate(
        b1.cdp,
        `document.body.innerText.includes("拒绝 conntrack") || document.body.innerText.includes("allow_conntrack_details")`,
      ),
    10000,
    "unauthorized node detail rejection",
  );

  if (consoleErrors.length > 0) {
    throw new Error(`browser console errors: ${consoleErrors.join(" | ")}`);
  }
  console.log("phase3_issue23_browser PASS");
} catch (err) {
  if (b1) {
    const txt = await evaluate(b1.cdp, "document.body.innerText").catch(() => "");
    console.error("=== b1 innerText ===\n" + txt);
  }
  throw err;
} finally {
  if (b2) {
    b2.cdp.ws.close();
    b2.proc.kill("SIGTERM");
  }
  if (b1) {
    b1.cdp.ws.close();
    b1.proc.kill("SIGTERM");
  }
}
