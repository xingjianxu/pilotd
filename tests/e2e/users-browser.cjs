const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(15000);
    const errors = [];
    const methods = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (req) => {
      if (req.url().includes("/users/")) methods.push(req.method());
    });
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    assert.equal(methods.length, 0);
    const panel = page.getByRole("region", { name: "节点用户与登录" });
    for (const [tab, view] of [
      ["用户与登录", "accounts"], ["在线会话", "sessions"],
      ["登录历史", "history"], ["认证失败", "failures"],
    ]) {
      const [res] = await Promise.all([
        page.waitForResponse((r) => r.url().endsWith("/users/" + view)),
        view === "accounts" ? click(tab) : panel.getByRole("button", { name: tab, exact: true }).click(),
      ]);
      assert.equal(res.headers()["cache-control"], "no-store");
      if (view === "accounts") {
        assert.equal(res.status(), 200);
        const search = panel.getByLabel("搜索用户与登录");
        await search.fill("root");
        await panel.getByText("root", { exact: true }).first().waitFor();
        await page.setViewportSize({ width: 390, height: 844 });
        const account = panel.getByRole("listitem").filter({
          has: page.getByText("root", { exact: true }),
        });
        await account.getByText("最后登录", { exact: true }).waitFor();
        await account.getByText("来源 / 终端", { exact: true }).waitFor();
        await account.getByText("主目录", { exact: true }).waitFor({ state: "hidden" });
        await account.getByText("详情", { exact: true }).click();
        await account.getByText("主目录", { exact: true }).waitFor();
        await page.setViewportSize({ width: 1280, height: 900 });
        await search.fill("no_such_search_value_117");
        await panel.getByText("没有符合搜索条件的记录").waitFor();
      }
      if (res.ok()) assert.equal((await res.json()).view, view);
    }
    const failure = { user: "test", host: "192.0.2.1", time: 1700000000, reason: "password" };
    await page.route("**/users/failures", (route) => route.fulfill({ json: {
      view: "failures", source: "journal", collected_at_secs: 1700000005,
      failures: [failure, failure], warnings: [], truncated: true,
    } }));
    await click("刷新认证失败");
    await panel.getByText("口令认证失败", { exact: true }).first().waitFor();
    assert.equal(await panel.getByText("2", { exact: true }).count(), 2);
    await panel.getByText(/已达到扫描/).waitFor();
    const hidden = (value) => page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
      document.dispatchEvent(new Event("visibilitychange"));
    }, value);
    const count = methods.length;
    await hidden(true);
    await panel.getByText(/已达到扫描/).waitFor({ state: "hidden" });
    assert.equal(methods.length, count);
    await hidden(false);
    await panel.getByText(/已达到扫描/).waitFor();
    await click("系统服务");
    const after = methods.length;
    await page.waitForTimeout(1000);
    assert.equal(methods.length, after);
    assert.ok(methods.length >= 5 && methods.every((m) => m === "GET"));
    assert.deepEqual(errors, []);
    console.log("Users browser E2E PASS");
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
