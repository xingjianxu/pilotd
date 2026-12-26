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
        const ws = new WebSocket("wss://" + location.host + "/api/v1/nodes/dev-local/shell/ws");
        ws.onopen = () => ws.send(JSON.stringify({ csrf_token: mode === "csrf" ? "" : csrf_token,
          cols: 80, rows: 24, ...(mode === "override" ? { user: "root" } : {}) }));
        ws.onmessage = ({ data }) => { ws.close(); resolve(data); };
        ws.onclose = () => resolve("closed");
      });
    }, mode);
    await page.goto(url);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    if (mode === "missing") {
      assert.equal(await probe("csrf"), "denied");
      assert.equal(await probe("override"), "invalid");
      await click("Shell");
      await page.getByText(/节点没有安装 Zellij/).waitFor();
      return;
    }
    await enter();
    if (mode === "attach") {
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
