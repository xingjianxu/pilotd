import { spawn } from "node:child_process";
import fs from "node:fs";

const [chromeBin, baseUrl, spki, userDataDir] = process.argv.slice(2);
if (!chromeBin || !baseUrl || !spki || !userDataDir) {
  console.error("missing args");
  process.exit(2);
}

fs.mkdirSync(userDataDir, { recursive: true });
const port = 19822 + Math.floor(Math.random() * 500);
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
    () => evaluate(cdp, `document.body.innerText.includes("节点配置")`),
    10000,
    "config tab button",
  );
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("节点配置")).click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("node-cfg-e2e") && document.body.innerText.includes("下发采集配置")`),
    10000,
    "node-cfg-e2e config table",
  );

  // Set sys interval_ms to 1000 (below Agent's 4000 floor) and submit -> expect clamped v1!
  await evaluate(
    cdp,
    `(() => {
      const inp = document.querySelector('input[aria-label="sys interval_ms"]');
      if (!inp) throw new Error("sys interval_ms input missing");
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(inp, "1000");
      inp.dispatchEvent(new Event("input", { bubbles: true }));
      Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("下发采集配置")).click();
    })()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("期望 v1") && document.body.innerText.includes("生效 v1") && document.body.innerText.includes("已钳制生效")`),
    10000,
    "clamped v1 ack rendered",
  );

  // Enable unauthorized ebpf_net and submit -> expect rejected_policy while effective stays v1!
  await evaluate(
    cdp,
    `(() => {
      const sw = document.querySelector('[aria-label="ebpf_net enabled"]');
      if (!sw) throw new Error("ebpf_net enabled switch missing");
      sw.click();
    })()`,
  );
  await new Promise((r) => setTimeout(r, 150));
  await evaluate(
    cdp,
    `Array.from(document.querySelectorAll("button")).find((b) => b.textContent.includes("下发采集配置")).click()`,
  );
  await waitFor(
    () => evaluate(cdp, `document.body.innerText.includes("期望 v2") && document.body.innerText.includes("生效 v1") && document.body.innerText.includes("本地策略拒绝")`),
    10000,
    "rejected_policy v2 rendered",
  );

  const diagText = await evaluate(cdp, `document.body.innerText`);
  if (!diagText.includes("SQLite 体积") || !diagText.includes("序列缺口记录")) {
    throw new Error("missing diagnostics panels on config page");
  }
  console.log("phase2_issue16 browser PASS");
} finally {
  cdp?.ws?.close();
  chrome.kill("SIGTERM");
}
