// Optional real browser exercise against the isolated deployment in systemd.sh.
const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(12000);
    const errors = [];
    const subscriptions = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("websocket", (ws) => ws.on("framesent", ({ payload }) => {
      if (typeof payload === "string" && payload.includes('journal_')) {
        subscriptions.push(JSON.parse(payload).type);
      }
    }));
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("arch-e2e");
    await click("系统服务");
    const serviceSearch = page.getByLabel("搜索服务名称");
    await page.setViewportSize({ width: 390, height: 844 });
    await serviceSearch.fill("broken");
    const failed = page.getByRole("listitem").filter({ hasText: "broken.service" });
    await failed.getByText("失败", { exact: true }).waitFor();
    await failed.getByRole("button", { name: "查看日志 broken.service", exact: true }).waitFor();
    await failed.getByRole("button", { name: "启动 broken.service", exact: true }).waitFor({ state: "hidden" });
    await failed.getByText("详情", { exact: true }).click();
    await failed.getByRole("button", { name: "启动 broken.service", exact: true }).waitFor();
    await page.setViewportSize({ width: 1280, height: 900 });
    await serviceSearch.fill("fixture");
    await page.getByLabel("筛选服务运行状态").selectOption("inactive");
    await click("启动 fixture.service");
    await click("确认启动");
    await page.getByLabel("筛选服务运行状态").selectOption("");
    await page.getByText("fixture.service 的启动任务已完成。", { exact: true }).waitFor();
    await click("查看日志 fixture.service");
    await page.getByText("当前 200 条", { exact: true }).waitFor();
    await click("加载更早日志");
    await page.waitForFunction(() => document.querySelectorAll(".journal-entry").length > 200);
    await click("滚动到底部");
    await click("实时跟随");
    const count = () => page.locator(".journal-entry").count();
    const waitForNew = (n) => page.waitForFunction(
      (before) => document.querySelectorAll(".journal-entry").length > before,
      n,
    );
    await waitForNew(await count());
    await click("暂停跟随");
    const paused = await count();
    await page.waitForTimeout(1500);
    assert.equal(await count(), paused);
    await click("恢复跟随");
    await waitForNew(paused);
    await page.keyboard.press("Escape");
    await click("系统日志");
    await page.getByText("当前 200 条", { exact: true }).waitFor();
    await click("加载更早日志");
    await page.waitForFunction(() => document.querySelectorAll(".journal-entry").length > 200);
    await page.getByLabel("搜索已加载日志").fill("pilotd-journal-marker-260");
    assert.equal(await count(), 1);
    await page.getByLabel("搜索已加载日志").fill("");
    await page.getByLabel("筛选事件分类").selectOption("service");
    await page.locator(".journal-entry-meta").filter({ hasText: "服务变更 · fixture.service" }).first().waitFor();
    await page.getByLabel("筛选日志级别").selectOption("3");
    await page.getByLabel("筛选事件分类").selectOption("alert");
    await page.getByLabel("筛选日志级别").selectOption("4");
    await page.getByText("当前 200 条", { exact: true }).waitFor();
    await click("查看最新");
    await click("实时跟随");
    await waitForNew(await count());
    await click("暂停跟随");
    const systemPaused = await count();
    await page.waitForTimeout(1500);
    assert.equal(await count(), systemPaused);
    await click("恢复跟随");
    await waitForNew(systemPaused);
    await page.getByLabel("筛选事件分类").selectOption("service");
    await click("实时跟随");
    await click("系统服务");
    await page.getByLabel("搜索服务名称").fill("fixture");
    await click("停止 fixture.service");
    await click("确认停止");
    await page.getByText("fixture.service 的停止任务已完成。", { exact: true }).waitFor();
    assert.deepEqual(subscriptions, [
      "journal_follow", "journal_cancel", "journal_follow", "journal_cancel",
      "system_journal_follow", "journal_cancel", "system_journal_follow", "journal_cancel",
      "system_journal_follow", "journal_cancel",
    ]);
    assert.deepEqual(errors, []);
    assert.equal(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]).includes("pilotd-journal-marker-")), false);
    console.log("Systemd browser E2E PASS");
  } finally {
    await browser.close();
  }
}

run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
