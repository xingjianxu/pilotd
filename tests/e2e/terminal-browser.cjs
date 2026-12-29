const assert = require("node:assert/strict");
const fs = require("node:fs");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const [, , url, root, key] = process.argv;
  const { password } = JSON.parse(fs.readFileSync(root + "/fixture.json"));
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", (err) => errors.push(err.message));
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    const login = async () => {
      await page.goto(url);
      await page.getByPlaceholder("输入访问密码").fill("1");
      await click("登录");
      await click("dev-local");
      await click("远程终端");
    };
    const connect = async (value) => {
      await page.getByLabel("SSH 口令").fill(value);
      await click("连接终端");
    };
    const terminal = page.locator(".xterm-rows");
    const ready = async () => {
      await page.waitForTimeout(700);
      await connect(password);
      await terminal.getByText("fixture-ready", { exact: false }).first().waitFor();
    };
    const terminalScript = "**/assets/xterm-*.js";
    if (key === "other") await page.route(terminalScript, route => route.abort());
    await login();
    if (key === "other") {
      await page.getByRole("alert").filter({ hasText: "终端加载失败" }).waitFor();
      await page.unroute(terminalScript);
      await page.reload();
      await connect(password);
      await page.getByText(/SSH 主机密钥不匹配/).waitFor();
      return;
    }
    // Exercise invalid first frames, concurrent admission and lack of browser ACKs.
    const firstStatus = (mode) => page.evaluate(async ({ password, mode }) => {
      const info = await (await fetch("/api/v1/auth/session")).json();
      const csrf_token = mode === "denied" ? "invalid" : info.csrf_token;
      return new Promise((resolve) => {
        const ws = new WebSocket((location.protocol === "https:" ? "wss://" : "ws://") + location.host + "/api/v1/nodes/dev-local/terminal/ws");
        const timer = setTimeout(() => { ws.close(); resolve("timeout"); }, 16000);
        ws.onopen = () => ws.send(JSON.stringify({ csrf_token, password, cols: 80, rows: 24 }));
        ws.onmessage = ({ data }) => {
          if (typeof data === "string" && data !== "ready") {
            clearTimeout(timer);
            resolve(data);
            ws.close();
          }
        };
      });
    }, { password, mode });
    if (key === "slow") {
      assert.equal(await firstStatus("denied"), "denied");
      fs.writeFileSync(root + "/delay", "");
      await connect(password);
      const events = () => fs.readFileSync(root + "/events", "utf8");
      for (let i = 0; i < 50 && !events().includes("pending"); ++i) await page.waitForTimeout(50);
      assert(events().includes("pending"));
      await click("断开连接");
      await page.waitForTimeout(2300);
      assert(!events().includes("open"));
      fs.unlinkSync(root + "/delay");
      assert.equal(await firstStatus("slow"), "slow");
      await ready();
      await page.keyboard.insertText("exit");
      await page.getByText("已退出 · 只读").waitFor();
      await page.waitForFunction(() => document.querySelector(".xterm-rows")?.textContent.includes("fixture-finished"));
      await click("清除屏幕");
      return;
    }
    // Hold the first font request through input, resize and disconnect.
    let releaseFont;
    const pendingFont = new Promise((resolve) => { releaseFont = resolve; });
    await page.route("**/maple-mono-*.woff2", async (route) => {
      await pendingFont;
      await route.continue();
    });
    await connect("wrong");
    await page.getByText(/SSH 认证失败/).waitFor();
    await ready();
    assert.equal(await firstStatus("busy"), "busy");
    await page.keyboard.insertText("terminal-test-input");
    await page.waitForFunction(() => document.querySelector(".xterm-rows")?.textContent.includes("terminal-test-input"));
    await page.setViewportSize({ width: 860, height: 720 });
    await page.waitForTimeout(300);
    await click("断开连接");
    releaseFont();
    await ready();
    await page.waitForFunction(() => getComputedStyle(document.querySelector(".xterm-rows")).fontFamily.includes("Maple Mono NF CN"));
    await click("系统服务");
    await click("远程终端");
    await ready();
    const post = (path) => page.evaluate(async (path) => {
      const session = await (await fetch("/api/v1/auth/session")).json();
      return (await fetch("/api/v1/" + path, {
        method: "POST", headers: { "X-CSRF-Token": session.csrf_token },
      })).ok;
    }, path);
    assert(await post("auth/logout"));
    await terminal.waitFor({ state: "detached" });
    await login();
    await ready();
    assert(await post("tokens/" + JSON.parse(fs.readFileSync(root + "/token.json")).token_id + "/revoke"));
    await terminal.waitFor({ state: "detached" });
    assert.deepEqual(errors, []);
    assert(!await page.evaluate((p) => JSON.stringify([sessionStorage, localStorage]).includes(p), password));
    console.log("Terminal browser E2E PASS");
  } finally {
    await browser.close();
  }
}
run().catch((err) => { console.error(err); process.exitCode = 1; });
