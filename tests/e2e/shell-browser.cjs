const assert = require("node:assert/strict");
const fs = require("node:fs");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const [, , url, root, mode] = process.argv;
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.stack));
    page.setDefaultTimeout(12000);
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    const text = (value) => page.getByText(value, { exact: true }).first().waitFor();
    const enter = async () => {
      await click("Shell");
      await page.getByRole("region", { name: "Shell" }).getByText("已连接", { exact: true }).waitFor();
      await page.waitForTimeout(1400);
      assert.equal(await page.getByLabel("SSH 口令").count(), 0);
    };
    const state = (file) => fs.readFileSync(root + "/home/" + file, "utf8").trim();
    const command = async (line, file) => {
      await page.keyboard.insertText(line);
      await page.keyboard.press("Enter");
      for (let i = 0; i < 80 && !fs.existsSync(root + "/home/" + file); ++i) await page.waitForTimeout(100);
      return state(file);
    };
    const save = (name) => command(`sh -c 'echo "$PPID $PWD" > "$HOME/${name}"'`, name);
    const probe = (mode) => page.evaluate(async (mode) => {
      const { csrf_token } = await (await fetch("/api/v1/auth/session")).json();
      return new Promise((resolve) => {
        const ws = new WebSocket((location.protocol === "https:" ? "wss://" : "ws://") + location.host + "/api/v1/nodes/dev-local/shell/ws");
        ws.onopen = () => ws.send(JSON.stringify({ csrf_token: mode === "csrf" ? "" : csrf_token,
          cols: 80, rows: 24, ...(mode === "override" ? { user: "root" } : {}) }));
        ws.onmessage = ({ data }) => { ws.close(); resolve(data); };
        ws.onclose = () => resolve("closed");
      });
    }, mode);
    const fonts = [];
    await page.route("**/maple-mono-*.woff2", (route) => {
      fonts.push(new URL(route.request().url()));
      return mode === "recover" ? route.abort() : route.continue();
    });
    await page.goto(url);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    if (mode === "missing") {
      assert.equal(await probe("csrf"), "denied");
      assert.equal(await probe("override"), "invalid");
      await click("Shell");
      await page.getByText(/节点没有安装 Zellij/).waitFor();
      // A node can install Zellij without disconnecting its Agent. Rechecking
      // must retry both the access check and the actual Shell connection.
      const retryInfo = page.waitForResponse(res => res.url().endsWith("/dev-local/shell"));
      const retrySocket = page.waitForEvent("websocket", ws => ws.url().endsWith("/dev-local/shell/ws"));
      await click("重新检查");
      assert.equal((await retryInfo).status(), 200);
      await retrySocket;
      await page.getByText(/节点没有安装 Zellij/).waitFor();
      assert.deepEqual(errors, []);
      return;
    }
    assert.equal(fonts.length, 0);
    await enter();
    if (mode === "attach") {
      await page.waitForFunction(() => getComputedStyle(document.querySelector(".xterm-rows")).fontFamily.includes("Maple Mono NF CN"));
      assert.equal(fonts.length, 1);
      // Print U+E0B0 and U+F120 via octal escapes so the login shell cannot filter private-use input.
      await command("printf '中文\\356\\202\\260\\357\\204\\240\\n'; touch font-test", "font-test");
      await page.waitForFunction(() => {
        const sample = "中文\ue0b0\uf120";
        const row = [...document.querySelectorAll(".xterm-rows > div")].find((r) => r.textContent.startsWith(sample));
        if (!row || !document.fonts.check('14px "Maple Mono NF CN"', sample)) return false;
        const ctx = document.createElement("canvas").getContext("2d");
        ctx.font = '14px "Maple Mono NF CN"';
        const cell = ctx.measureText("M").width;
        // Verify the rendered cells too, including xterm's cached letter spacing.
        const text = row.firstChild.firstChild;
        const range = document.createRange();
        range.setStart(text, 0);
        range.setEnd(text, 1);
        return Math.abs(range.getBoundingClientRect().width - 2 * cell) < 0.5 &&
          [...sample].every((char, i) => ctx.measureText(char).width === (i < 2 ? 2 : 1) * cell);
      });
      assert.equal(fonts.length, 2);
      assert(fonts.every((font) => font.origin === new URL(url).origin));
      assert.equal(await probe("busy"), "busy");
      await page.setViewportSize({ width: 940, height: 740 });
      await command('cd work; echo pilotd-shell-private-marker > "$HOME/marker"', "marker");
      assert.equal(state("marker"), "pilotd-shell-private-marker");
      const first = await save("first");
      assert(first.endsWith(" " + root + "/home/work"));
      await click("系统服务");
      await enter();
      assert.equal(await save("second"), first);
      await click("结束会话");
      await click("取消");
      await click("断开连接");
      await text("重新连接");
      await click("重新连接");
      await page.getByRole("region", { name: "Shell" }).getByText("已连接", { exact: true }).waitFor();
      await page.waitForTimeout(1400);
      assert.equal(await save("third"), first);
      await click("登出");
      await page.getByPlaceholder("输入访问密码").waitFor();
    } else if (mode === "recover") {
      assert.equal(fonts.length, 1);
      assert(!await page.locator(".xterm-rows").evaluate((rows) => getComputedStyle(rows).fontFamily.includes("Maple")));
      assert.equal(await save("recovered"), state("first"));
      await click("断开连接");
      await text("重新连接");
    } else {
      const first = state("first");
      const restored = await save("layout");
      assert.notEqual(first.split(" ")[0], restored.split(" ")[0]);
      assert(restored.endsWith(" " + root + "/home/work"));
      await click("结束会话");
      await click("确认结束");
      await page.getByText(/已结束 Zellij 会话/).waitFor();
      await page.waitForTimeout(1200);
      await click("重新连接");
      await page.getByRole("region", { name: "Shell" }).getByText("已连接", { exact: true }).waitFor();
      await page.waitForTimeout(1400);
      const after = await save("fresh");
      assert.notEqual(restored.split(" ")[0], after.split(" ")[0]);
      assert(after.endsWith(" " + root + "/home"));
      const token = JSON.parse(fs.readFileSync(root + "/token.json")).token_id;
      assert(await page.evaluate(async (token) => {
        const { csrf_token } = await (await fetch("/api/v1/auth/session")).json();
        return (await fetch("/api/v1/tokens/" + token + "/revoke", {
          method: "POST", headers: { "X-CSRF-Token": csrf_token },
        })).ok;
      }, token));
      await page.locator(".xterm-rows").waitFor({ state: "detached" });
    }
    assert.deepEqual(errors, []);
    console.log("Shell browser", mode, "PASS");
  } finally {
    await browser.close();
  }
}
run().catch((err) => { console.error(err); process.exitCode = 1; });
