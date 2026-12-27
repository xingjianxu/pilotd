const assert = require("node:assert/strict");
const { writeFile } = require("node:fs/promises");
const { join } = require("node:path");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const [, , url, parentName, workerName, fixtureDir] = process.argv;
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({
      ignoreHTTPSErrors: true,
      viewport: { width: 1440, height: 960 },
    });
    page.setDefaultTimeout(15000);
    const errors = [];
    const requests = [];
    const isList = (request) => request.url().endsWith("/processes") &&
      request.method() === "POST" && request.postDataJSON()?.scope === "list";
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (request) => {
      if (isList(request)) requests.push(request);
    });
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    const expectResponse = async (action) => {
      const [response] = await Promise.all([
        page.waitForResponse((res) => isList(res.request()) && res.ok()),
        action(),
      ]);
      return response.json();
    };
    const hidden = (value) => page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
      document.dispatchEvent(new Event("visibilitychange"));
    }, value);
    const noListRequests = async (millis) => {
      const count = requests.length;
      // Observe longer than one selected refresh interval.
      await page.waitForTimeout(millis);
      assert.equal(requests.length, count);
    };

    await page.goto(url);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    assert.equal(requests.length, 0);
    const first = await expectResponse(() => click("进程管理"));
    const parentPid = first.rows.find(({ name }) => name === parentName).pid;
    assert.ok(first.rows.some(({ name }) => name === workerName));

    const panel = page.getByRole("region", { name: "节点进程管理" });
    const detail = panel.getByRole("complementary", { name: "进程详情" });
    const findButton = (name) => panel.getByRole("button", { name, exact: true });
    const parent = findButton(parentName);
    const worker = findButton(workerName);
    const search = panel.getByLabel("搜索进程");
    await panel.getByText("更多筛选", { exact: true }).click();
    await panel.getByLabel("进程刷新周期").selectOption("1000");

    await search.fill("pd-");
    await parent.waitFor();
    await worker.waitFor();
    await findButton("名称").click();
    const listNames = async () => panel.getByRole("button", {
      name: /^pd-[ab]-/,
    }).allTextContents();
    const sortedFirst = await listNames();
    assert.equal(sortedFirst.length, 2);
    await findButton("名称").click();
    assert.deepEqual(await listNames(), sortedFirst.slice().reverse());

    await search.fill("");
    await findButton("进程树").click();
    await worker.click();
    await findButton("只看子树").click();
    await parent.waitFor({ state: "hidden" });
    await worker.waitFor();
    await findButton("转到父进程").click();
    await detail.getByText(parentName, { exact: true }).waitFor();
    await findButton("关闭详情").click();
    await findButton("收起 " + parentName + "（PID " + parentPid + "）").click();
    await worker.waitFor({ state: "hidden" });
    await findButton("展开 " + parentName + "（PID " + parentPid + "）").click();
    await worker.waitFor();

    await worker.click();
    await detail.getByRole("button", { name: "跟随进程", exact: true }).click();
    await detail.getByRole("button", { name: "取消跟随", exact: true }).waitFor();
    await expectResponse(async () => {});
    await detail.getByRole("button", { name: "取消跟随", exact: true }).waitFor();

    await findButton("暂停刷新").click();
    await findButton("列表").click();
    await search.fill("fixture-does-not-exist");
    await worker.waitFor({ state: "hidden" });
    await search.fill(workerName.toUpperCase());
    await worker.waitFor();
    await noListRequests(1250);
    await expectResponse(() => findButton("恢复刷新").click());
    await expectResponse(() => findButton("刷新进程").click());

    await hidden(true);
    await noListRequests(1250);
    await expectResponse(() => hidden(false));

    // A historical chart does not switch process management into history.
    await click("节点概览");
    await click("历史查询");
    await page.waitForFunction(() => window.__PILOTD_APP__.getSubscription()?.view === "history");
    await noListRequests(1250);
    await expectResponse(() => click("进程管理"));
    await page.waitForFunction(() => window.__PILOTD_APP__.getSubscription()?.view === "detail");
    assert.equal(await page.getByRole("button", { name: "历史查询", exact: true }).count(), 0);
    assert.equal(await page.getByRole("button", { name: "实时监控", exact: true }).count(), 0);

    for (const width of [390, 800]) {
      await page.setViewportSize({ width, height: 844 });
      await search.fill(parentName);
      await parent.click();
      const drawer = page.getByRole("dialog", { name: "进程详情", exact: true });
      await drawer.getByText(parentName, { exact: true }).waitFor();
      await drawer.getByRole("button", { name: "关闭详情", exact: true }).click();
      await drawer.waitFor({ state: "hidden" });
      await parent.waitFor();
      assert.equal(await search.inputValue(), parentName);
    }
    await page.setViewportSize({ width: 1440, height: 960 });
    await search.fill("");
    await worker.waitFor();
    await writeFile(join(fixtureDir, "worker.stop"), "");
    await worker.waitFor({ state: "hidden" });

    await click("系统服务");
    await noListRequests(1250);
    assert.deepEqual(errors, []);
    assert.ok(requests.length >= 5);
    assert.ok(requests.every((request) => request.headers()["x-csrf-token"]));
    assert.equal(await page.evaluate((names) => {
      const contents = JSON.stringify([sessionStorage, localStorage]);
      return names.some((name) => contents.includes(name));
    }, [parentName, workerName]), false);
    console.log("Process browser E2E PASS");
  } finally {
    await browser.close();
  }
}

run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
