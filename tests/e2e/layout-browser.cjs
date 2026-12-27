// Run only against the isolated monitors fixture.
const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const button = (name) => page.getByRole("button", { name, exact: true });
    const main = page.getByRole("main");
    const nav = page.getByRole("navigation", { name: "主导航" });
    const secondId = process.argv[3];
    const secondPath = `/nodes/${encodeURIComponent(secondId)}/metrics`;
    const checkPath = (path) => assert.equal(new URL(page.url()).pathname, path);
    const switcher = nav.getByRole("button", { name: "切换节点" });
    const listbox = page.getByRole("listbox", { name: "切换节点" });
    const showOptions = async () => {
      await switcher.click();
      const first = listbox.getByRole("option").first();
      await first.waitFor();
      assert.equal(await first.innerText(), "多节点总览");
      return first;
    };
    const selectOverview = async () => {
      await (await showOptions()).click();
      await checkPage("多节点对比总览");
      checkPath("/");
      assert.deepEqual(await demands(), ["sys", "net_if"]);
    };
    const resize = (width) => page.setViewportSize({ width, height: 840 });
    const checkPage = async (title) => {
      await main.getByRole("heading", { level: 1, name: title, exact: true }).waitFor();
      await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
      const overflow = await page.evaluate(() =>
        [...document.querySelectorAll("body, header, main, .page-stack")]
          .filter((el) => el.scrollWidth > el.clientWidth + 1)
          .map((el) => [el.tagName, el.scrollWidth, el.clientWidth]));
      assert.deepEqual(overflow, [], title);
    };
    const demands = () => page.evaluate(() =>
      window.__PILOTD_APP__.getSubscription().requests.map((r) => r.module_id));
    await resize(1920);
    for (const path of ["/nodes/test.example/missing.js", "/assets/missing.js", "/api/missing"]) {
      assert.equal((await page.request.get(process.argv[2] + path)).status(), 404);
    }
    await page.goto(process.argv[2] + "/nodes/dev-local/memory");
    await page.getByPlaceholder("输入访问密码").fill("1");
    await button("登录").click();
    await checkPage("内存");
    checkPath("/nodes/dev-local/memory");
    await page.getByLabel("返回总览").click();
    await checkPage("多节点对比总览");
    checkPath("/");
    const nodes = main.getByRole("region", { name: "节点列表" });
    const nodeName = (id) => nodes.getByRole("button", { name: id, exact: true });
    await nodeName(secondId).waitFor();
    await checkPage("多节点对比总览");
    assert.equal(await nodes.getByRole("listitem").count(), 2);
    for (const id of ["dev-local", secondId]) {
      const row = nodes.getByRole("listitem").filter({ has: button(id) });
      await row.getByText("在线", { exact: true }).waitFor();
      assert.match(await row.innerText(), /CPU 使用率/);
      assert.match(await row.innerText(), /MEM 占用率/);
      assert.equal(await row.getByRole("button").count(), 1);
    }
    await main.getByLabel("趋势节点").selectOption(secondId);
    await main.getByText(`节点: ${secondId}`, { exact: true }).waitFor();
    assert.deepEqual(await demands(), ["sys", "net_if"]);
    assert.ok(await page.evaluate((id) => window.__PILOTD_APP__.getSubscription().requests
      .every((r) => r.node_id === id && r.interval_ms === 1000), secondId));
    // The second Agent has no configured intervals. Its first regular CPU
    // sample needs two readings, so the first few seconds are live only.
    await page.waitForFunction((id) => {
      const series = window.__PILOTD_APP__.getOverviewState().seriesByNode[id];
      return series?.cpu.length >= 3;
    }, secondId);
    const now = Date.now();
    const history = await page.request.get(process.argv[2] + "/api/v1/nodes/" +
      encodeURIComponent(secondId) + "/history?metric_ids=sys.cpu.utilization&start_ms=" +
      (now - 60_000) + "&end_ms=" + (now + 1000));
    assert.equal(history.status(), 200);
    const data = await history.json();
    assert.equal(data.granularity_ms, 30000);
    assert.deepEqual(data.series.flatMap((s) => s.points), []);
    await nodeName(secondId).press("Enter");
    await checkPage("节点概览");
    checkPath(secondPath);
    await page.reload();
    await checkPage("节点概览");
    checkPath(secondPath);
    assert.equal(await switcher.getAttribute("title"), secondId);
    assert.deepEqual(await demands(), ["sys", "net_if"]);
    await selectOverview();
    assert.equal(await nav.getByRole("button", { name: "多节点总览" }).count(), 0);
    assert.equal(await button("节点概览").count(), 0);
    await button("节点配置").click();
    await checkPage("节点配置与安全诊断");
    checkPath("/config");
    await button("节点 Token").click();
    await checkPage("节点 Token");
    checkPath("/tokens");
    await page.goBack();
    await checkPage("节点配置与安全诊断");
    checkPath("/config");
    await selectOverview();
    assert.ok((await main.boundingBox()).width > 1440);
    await resize(1440);
    await button("收起侧边栏").click();
    await page.reload();
    await showOptions();
    await listbox.getByRole("option", { name: secondId }).click();
    await checkPage("节点概览");
    await selectOverview();
    await button("展开侧边栏").click();
    await nodeName("dev-local").click();
    await checkPage("节点概览");
    assert.equal(await switcher.getAttribute("title"), "dev-local");
    assert.equal(await button("节点配置").count(), 0);
    assert.equal(await button("节点 Token").count(), 0);
    assert.equal(await main.getByLabel("切换节点").count(), 0);
    await main.locator(".chart-host").first().waitFor();
    await main.evaluate((el) => el.scrollTo(0, el.scrollHeight));
    await button("内存").press("Enter");
    await checkPage("内存");
    assert.equal(await main.evaluate((el) => el.scrollTop), 0);
    assert.equal(await button("内存").getAttribute("aria-current"), "page");
    assert.deepEqual(await demands(), []);
    checkPath("/nodes/dev-local/memory");
    await button("内存").click();
    await page.goBack();
    await checkPage("节点概览");
    checkPath("/nodes/dev-local/metrics");
    assert.deepEqual(await demands(), ["sys", "net_if"]);
    await page.goForward();
    await checkPage("内存");
    checkPath("/nodes/dev-local/memory");
    assert.deepEqual(await demands(), []);
    for (const id of [secondId, "dev-local"]) {
      await showOptions();
      const search = page.getByPlaceholder("搜索节点 ID");
      await search.fill(id.slice(0, 6));
      await listbox.getByRole("option", { name: id }).waitFor();
      assert.equal(await listbox.getByRole("option").count(), 1);
      await search.press("Enter");
      await checkPage("节点概览");
      assert.equal(await switcher.getAttribute("title"), id);
      assert.ok(await nav.evaluate((el) => el.scrollWidth <= el.clientWidth));
      await page.waitForFunction((id) => {
        const sub = window.__PILOTD_APP__.getSubscription();
        return sub.node_ids[0] === id && sub.requests.length === 2 &&
          sub.requests.every((request) => request.node_id === id);
      }, id);
    }
    await page.goBack();
    await checkPage("节点概览");
    checkPath(secondPath);
    assert.equal(await switcher.getAttribute("title"), secondId);
    await page.goForward();
    await checkPage("节点概览");
    checkPath("/nodes/dev-local/metrics");
    assert.equal(await switcher.getAttribute("title"), "dev-local");
    await resize(1024);
    await button("展开侧边栏").waitFor();
    await page.getByLabel("CPU 视图").selectOption("cores");
    await button("历史查询").click();
    await page.getByLabel("CPU 视图").waitFor({ state: "hidden" });
    assert.deepEqual(await demands(), []);
    await button("实时监控").click();
    await button("实时连接明细").click();
    await checkPage("实时连接明细");
    assert.deepEqual(await demands(), ["sys", "net_if", "conntrack"]);
    checkPath("/nodes/dev-local/flows");
    await page.goBack();
    await checkPage("节点概览");
    assert.deepEqual(await demands(), ["sys", "net_if"]);
    await page.goForward();
    await checkPage("实时连接明细");
    assert.deepEqual(await demands(), ["sys", "net_if", "conntrack"]);
    await button("暂停明细").click();
    await button("恢复明细").waitFor();
    assert.deepEqual(await demands(), ["sys", "net_if"]);
    await resize(390);
    const navigate = async (name, title = name) => {
      await button("打开导航").click();
      await nav.getByRole("button", { name, exact: true }).click();
      await nav.waitFor({ state: "hidden" });
      await checkPage(title);
    };
    await navigate("节点概览");
    await button("深色").click();
    await button("浅色").waitFor();
    await main.locator(".chart-host").first().waitFor();
    assert.equal(await main.locator(".charts-grid").first().evaluate((el) =>
      getComputedStyle(el).gridTemplateColumns.split(" ").length), 1);
    for (const name of [
      "内存", "磁盘 I/O", "资源压力 PSI", "硬件健康", "磁盘", "实时连接明细", "内网设备", "域名流量",
      "网络与拓扑", "DHCP", "进程管理", "系统服务", "系统日志", "用户与登录", "Agent 诊断", "远程终端", "Shell",
    ]) {
      await navigate(name);
      assert.equal(await page.getByLabel("CPU 视图").count(), 0);
    }
    checkPath("/nodes/dev-local/shell");
    await button("打开导航").click();
    await selectOverview();
    await nav.waitFor({ state: "hidden" });
    await main.getByLabel("趋势节点").selectOption(secondId);
    await checkPage("多节点对比总览");
    assert.ok(await nodes.evaluate((el) => el.scrollWidth <= el.clientWidth));
    await navigate("节点配置", "节点配置与安全诊断");
    await page.getByTestId("config-version-bar").waitFor();
    await checkPage("节点配置与安全诊断");
    await navigate("节点 Token");
    const field = page.getByPlaceholder("节点 ID", { exact: false });
    await field.fill("layout-test");
    await resize(1440);
    await nav.waitFor();
    assert.equal(await field.inputValue(), "layout-test");
    await selectOverview();
    for (const path of ["/nodes/%ZZ/memory", "/nodes/dev-local/invalid", "/nodes/missing/flows"]) {
      await page.goto(process.argv[2] + path);
      await checkPage("多节点对比总览");
      await page.waitForURL(process.argv[2] + "/");
      assert.deepEqual(await demands(), ["sys", "net_if"]);
    }
    await page.goto(process.argv[2] + "/tokens");
    await checkPage("节点 Token");
    await button("登出").click();
    await button("登录").waitFor();
    checkPath("/");
    assert.deepEqual(errors, []);
    console.log("Console layout and navigation PASS");
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
