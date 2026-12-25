import { spawn } from "node:child_process";
import fs from "node:fs";

const [chromeBin, baseUrl, spki, userDataDir, nodeA, nodeB] = process.argv.slice(2);
if (!chromeBin || !baseUrl || !spki || !userDataDir || !nodeA || !nodeB) {
  console.error("usage: phase4_issue32_browser.mjs <chrome> <url> <spki> <profile> <nodeA> <nodeB>");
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
          await cdp.send("Runtime.enable");
          await cdp.send("Page.enable");
          return { proc, cdp };
        }
      }
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  proc.kill("SIGKILL");
  throw new Error("failed to attach to chromium CDP");
}

async function evalJs(cdp, expression) {
  const res = await cdp.send("Runtime.evaluate", {
    expression,
    awaitPromise: true,
    returnByValue: true,
  });
  if (res.exceptionDetails) {
    throw new Error(`JS error: ${JSON.stringify(res.exceptionDetails)}`);
  }
  return res.result?.value;
}

async function waitFor(cdp, label, fnExpr, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ok = await evalJs(cdp, fnExpr);
    if (ok) return ok;
    await new Promise((r) => setTimeout(r, 150));
  }
  const snippet = await evalJs(cdp, `document.body?.innerText?.slice(0, 1200) || ""`);
  throw new Error(`timeout waiting for ${label}; page snippet:\n${snippet}`);
}

async function clickButtonByText(cdp, text) {
  const clicked = await evalJs(
    cdp,
    `(() => {
      const btns = Array.from(document.querySelectorAll("button"));
      const b = btns.find((el) => el.textContent && el.textContent.trim() === ${JSON.stringify(text)});
      if (!b) return false;
      b.click();
      return true;
    })()`,
  );
  if (!clicked) throw new Error(`button not found: ${text}`);
}

async function setSelectValue(cdp, ariaLabel, value) {
  const changed = await evalJs(
    cdp,
    `(() => {
      const sel = document.querySelector(${JSON.stringify(`select[aria-label="${ariaLabel}"]`)});
      if (!sel) return false;
      const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set;
      setter.call(sel, ${JSON.stringify(value)});
      sel.dispatchEvent(new Event("change", { bubbles: true }));
      return true;
    })()`,
  );
  if (!changed) throw new Error(`select not found: ${ariaLabel}`);
}

const { proc, cdp } = await launchBrowser(userDataDir, 19232);
try {
  await cdp.send("Page.navigate", { url: `${baseUrl}/` });
  await waitFor(cdp, "login input", `Boolean(document.querySelector('input[type="password"]'))`);
  await evalJs(
    cdp,
    `(() => {
      const input = document.querySelector('input[type="password"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
      setter.call(input, "1");
      input.dispatchEvent(new Event("input", { bubbles: true }));
      document.querySelector('button[type="submit"]').click();
    })()`,
  );

  await waitFor(cdp, "WS connected", `document.querySelector('[data-testid="ws-state-tag"]')?.textContent?.includes("已连接")`);
  await waitFor(
    cdp,
    "nodeA visible",
    `document.body.innerText.includes(${JSON.stringify(nodeA)}) && document.body.innerText.includes(${JSON.stringify(nodeB)})`,
  );

  // Open nodeA detail page
  await evalJs(
    cdp,
    `(() => {
      const rows = Array.from(document.querySelectorAll("tr"));
      const target = rows.find((r) => r.textContent && r.textContent.includes(${JSON.stringify(nodeA)}));
      const btn = target ? Array.from(target.querySelectorAll("button")).find((b) => b.textContent.includes("详情")) : null;
      if (btn) { btn.click(); return true; }
      return false;
    })()`,
  );
  await waitFor(cdp, "detail page", `document.body.innerText.includes("域名分析")`);

  // Switch to Domains sub-tab (live mode)
  await clickButtonByText(cdp, "域名分析");
  await waitFor(
    cdp,
    "live domains loaded",
    `document.body.innerText.includes("双重覆盖状态（实时窗口）") && document.body.innerText.includes("未授权")`,
  );

  // Scenario 3: domain_attr is unauthorized -> must NOT request BoostLease for domain_attr
  const liveSub = await evalJs(cdp, `window.__PILOTD_APP__?.getSubscription()`);
  if (!liveSub || liveSub.requests.some((r) => r.module_id === "domain_attr")) {
    throw new Error(`unauthorized domain_attr should not request BoostLease: ${JSON.stringify(liveSub)}`);
  }

  // Switch to 30-day history mode
  await clickButtonByText(cdp, "30 天历史排行");
  await waitFor(
    cdp,
    "history domains rendered",
    `document.body.innerText.includes("alpha.example") && document.body.innerText.includes("other（长尾/溢出归并 · 估算）") && document.body.innerText.includes("unknown（未归属）")`,
  );

  // Verify history mode does NOT request domain_attr lease
  const histSub = await evalJs(cdp, `window.__PILOTD_APP__?.getSubscription()`);
  if (!histSub || histSub.requests.some((r) => r.module_id === "domain_attr")) {
    throw new Error(`history domains should not request domain_attr lease: ${JSON.stringify(histSub)}`);
  }

  // Verify estimation banner & all evidence labels & dual coverage statuses
  const bodyText = await evalJs(cdp, `document.body.innerText`);
  const requiredTokens = [
    "长期排行为估算值",
    "估算",
    "部分覆盖",
    "完整",
    "DNS 应答",
    "TLS SNI",
    "维度归并（估算）",
    "加密 DNS",
    "TLS ECH",
    "QUIC",
    "代理复用",
    "共享 IP",
    "映射过期",
    "beta.example",
  ];
  for (const tok of requiredTokens) {
    if (!bodyText.includes(tok)) {
      throw new Error(`missing expected token in domains history view: ${tok}`);
    }
  }

  // Check exact coverage ratio for nodeA all directions (lan_ingress + wan_egress separate rows!)
  // lan_ingress: alpha(1000)+other(200)=1200 attributed, unknown: enc(100)+ech(100)+quic(100)+proxy(100)+shared(100)+expired(100)=600 -> observed=1800 -> 66.7%
  if (!bodyText.includes("66.7%")) {
    throw new Error(`expected lan_ingress attribution coverage 66.7% in body:\n${bodyText.slice(0, 2000)}`);
  }

  // Scenario 1: Filter direction = download -> only beta.example (wan_egress/download) remains
  await setSelectValue(cdp, "筛选方向", "download");
  await waitFor(
    cdp,
    "download filter applied",
    `!document.body.innerText.includes("alpha.example") && document.body.innerText.includes("beta.example")`,
  );

  // Scenario 2: Filter direction = egress (zero denominator) -> displays 无数据, NOT 0.0%
  await setSelectValue(cdp, "筛选方向", "egress");
  await waitFor(
    cdp,
    "egress zero-denom displays 无数据",
    `document.body.innerText.includes("分母为 0，归属覆盖率：无数据")`,
  );
  const emptyBody = await evalJs(cdp, `document.body.innerText`);
  if (emptyBody.includes("0.0%")) {
    throw new Error("zero-denominator view fabricated 0.0% coverage");
  }

  // Reset direction filter, switch node to nodeB
  await setSelectValue(cdp, "筛选方向", "");
  await waitFor(cdp, "nodeA restored", `document.body.innerText.includes("alpha.example")`);
  await setSelectValue(cdp, "筛选观测点", "wan_egress");
  await waitFor(
    cdp,
    "wan_egress filter applied",
    `!document.body.innerText.includes("alpha.example") && document.body.innerText.includes("beta.example")`,
  );
  await setSelectValue(cdp, "筛选观测点", "");

  await setSelectValue(cdp, "切换节点", nodeB);
  await clickButtonByText(cdp, "域名分析");
  await clickButtonByText(cdp, "30 天历史排行");
  await waitFor(
    cdp,
    "nodeB history domain loaded",
    `document.body.innerText.includes("gamma.nodeb.test")`,
  );

  // Top-level history query mode produces zero boost leases
  await clickButtonByText(cdp, "历史查询（不提频）");
  await waitFor(
    cdp,
    "global history subscription has zero requests",
    `(() => {
      const s = window.__PILOTD_APP__?.getSubscription();
      return s && s.view === "history" && s.requests.length === 0;
    })()`,
  );

  // Dark theme + viewport check (no horizontal document overflow)
  await clickButtonByText(cdp, "深色");
  await new Promise((r) => setTimeout(r, 200));
  const overflow1440 = await evalJs(
    cdp,
    `document.documentElement.scrollWidth > document.documentElement.clientWidth`,
  );
  if (overflow1440) {
    throw new Error("horizontal overflow detected at 1440x900");
  }
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 1024,
    height: 768,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await new Promise((r) => setTimeout(r, 200));
  const overflow1024 = await evalJs(
    cdp,
    `(() => {
      if (document.documentElement.scrollWidth <= document.documentElement.clientWidth) return null;
      const vw = document.documentElement.clientWidth;
      const bad = Array.from(document.querySelectorAll("*"))
        .filter((el) => el.getBoundingClientRect().right > vw + 1)
        .slice(0, 5)
        .map((el) => ({ tag: el.tagName, cls: el.className, w: Math.round(el.getBoundingClientRect().right) }));
      return { sw: document.documentElement.scrollWidth, cw: vw, bad };
    })()`,
  );
  if (overflow1024) {
    throw new Error(`horizontal overflow detected at 1024x768: ${JSON.stringify(overflow1024)}`);
  }

  if (consoleErrors.length > 0) {
    throw new Error(`console errors detected: ${consoleErrors.join(" | ")}`);
  }

  console.log("phase4_issue32_browser PASS");
} finally {
  try {
    cdp.ws.close();
  } catch {}
  proc.kill("SIGKILL");
}
