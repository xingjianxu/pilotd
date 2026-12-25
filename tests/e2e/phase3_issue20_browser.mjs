import { spawn } from "node:child_process";
import fs from "node:fs";

const [chromeBin, baseUrl, spki, userDataDir, expectedWgPubKey, expectedNeighborMac] =
  process.argv.slice(2);
if (!chromeBin || !baseUrl || !spki || !userDataDir || !expectedWgPubKey || !expectedNeighborMac) {
  console.error("missing args");
  process.exit(2);
}

fs.mkdirSync(userDataDir, { recursive: true });
const port = 20050 + Math.floor(Math.random() * 400);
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
const consoleErrors = [];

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
  await cdp.send("Runtime.enable");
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
    () => evaluate(cdp, `document.body.innerText.includes("node-net-e2e") && document.body.innerText.includes("node-net-degraded") && document.body.innerText.includes("详情")`),
    10000,
    "overview node rows",
  );
  await evaluate(
    cdp,
    `(() => {
      const row = Array.from(document.querySelectorAll("tr")).find((r) => r.innerText.includes("node-net-e2e"));
      row.querySelector("button").click();
    })()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("网络与拓扑")`),
    10000,
    "topology sub-tab button",
  );
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.trim() === "网络与拓扑").click()`,
  );
  await waitFor(
    () =>
      evaluate(
        cdp,
        `(() => {
          const text = document.body.innerText;
          return text.includes("veth0.100") && text.includes("100") && text.includes(${JSON.stringify(expectedWgPubKey)}) && text.includes(${JSON.stringify(expectedNeighborMac)});
        })()`,
      ),
    15000,
    "topology tables with VLAN 100, WireGuard pubkey, and neighbor MAC",
  );

  // Filter routes down to a single route and verify count shrinks.
  await evaluate(
    cdp,
    `(() => {
      const input = document.querySelector('input[aria-label="筛选路由"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(input, "10.200.1.55/32");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    })()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("路由 1 / ") && document.body.innerText.includes("10.200.1.55/32")`),
    5000,
    "filtered route count",
  );

  // Return to overview and verify node-net-degraded displays the degradation alert.
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.trim() === "返回总览").click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("node-net-degraded")`),
    10000,
    "overview after returning",
  );
  await evaluate(
    cdp,
    `(() => {
      const row = Array.from(document.querySelectorAll("tr")).find((r) => r.innerText.includes("node-net-degraded"));
      row.querySelector("button").click();
    })()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("网络与拓扑")`),
    10000,
    "degraded topology sub-tab button",
  );
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.trim() === "网络与拓扑").click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("拓扑采集降级") && document.body.innerText.includes("veth0.100")`),
    15000,
    "degraded alert and veth0.100 on node-net-degraded",
  );

  const lowerDom = await evaluate(cdp, `document.body.innerText.toLowerCase()`);
  if (lowerDom.includes("private") || lowerDom.includes("preshared")) {
    throw new Error("DOM must not contain private or preshared key strings");
  }
  if (consoleErrors.length > 0) {
    throw new Error(`console errors: ${consoleErrors.join(" | ")}`);
  }
  console.log("phase3_issue20 browser PASS");
} finally {
  cdp?.ws?.close();
  chrome.kill("SIGTERM");
}
