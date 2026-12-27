const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true, viewport: { width: 1400, height: 970 } });
    page.setDefaultTimeout(12000);
    const errors = [];
    const ranges = [];
    let liveRequests = 0;
    page.on("pageerror", (e) => { errors.push(e.message); console.error(e.message); });
    page.on("request", (req) => {
      const url = new URL(req.url());
      const params = url.searchParams;
      if (params.get("memory") === "true") liveRequests++;
      if (params.get("metric_ids")?.includes("sys.mem.breakdown_bytes")) {
        ranges.push([Number(params.get("start_ms")), Number(params.get("end_ms"))]);
      }
    });
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    await page.getByRole("button", { name: "内存", exact: true }).waitFor();
    assert.equal(ranges.length, 0);
    assert.equal(liveRequests, 0);
    await click("历史查询");
    await page.waitForFunction(() => window.__PILOTD_APP__.getSubscription()?.view === "history");
    await click("内存");
    const panel = page.getByRole("region", { name: "节点内存" });
    const charts = panel.locator(".u-over");
    await charts.nth(3).waitFor();
    assert.deepEqual(ranges.map(([a, b]) => (b - a) / 86400000).sort((a,b) => a-b), [1,7,30,365]);
    assert.equal(new Set(ranges.map(([,b]) => b)).size, 1);
    await panel.getByRole("button", { name: "应用及其他" }).nth(3).waitFor();
    const slabs = panel.getByRole("button", { name: "Slab" });
    await slabs.first().click();
    assert.deepEqual(await slabs.evaluateAll((els) => els.map((e) => e.ariaPressed)), Array(4).fill("false"));
    await slabs.first().click();
    if (process.env.PILOTD_MEMORY_SCREEN) await panel.screenshot({ path: process.env.PILOTD_MEMORY_SCREEN + ".history.png" });
    const dragZoom = async () => {
      await charts.first().scrollIntoViewIfNeeded();
      const box = await charts.first().boundingBox();
      await page.mouse.move(box.x + box.width * 0.65, box.y + 40);
      await page.mouse.down();
      await page.mouse.move(box.x + box.width * 0.95, box.y + 40, { steps: 6 });
      await page.mouse.up();
      await panel.getByRole("button", { name: "恢复范围" }).waitFor();
    };
    await dragZoom();
    await click("恢复范围");
    await charts.nth(3).waitFor();
    assert.deepEqual(ranges.at(-1), ranges[0]);

    // Memory owns its switch even when opened from a historical node overview.
    assert.equal(await page.getByRole("button", { name: "历史查询", exact: true }).count(), 0);
    assert.equal(await page.getByRole("button", { name: "实时监控", exact: true }).count(), 0);
    const historyMode = panel.getByRole("button", { name: "历史四图", exact: true });
    const liveMode = panel.getByRole("button", { name: "实时内存", exact: true });
    assert.equal(await historyMode.getAttribute("aria-pressed"), "true");
    assert.equal(await liveMode.getAttribute("aria-pressed"), "false");
    await page.waitForFunction(() => {
      const sub = window.__PILOTD_APP__.getSubscription();
      return sub?.view === "history" && sub.requests.length === 0;
    });
    assert.equal(liveRequests, 0);
    await liveMode.click();
    assert.equal(await historyMode.getAttribute("aria-pressed"), "false");
    assert.equal(await liveMode.getAttribute("aria-pressed"), "true");
    await page.waitForFunction(() => {
      const sub = window.__PILOTD_APP__.getSubscription();
      const requests = sub?.requests;
      return sub?.view === "detail" && requests.length === 1 &&
        requests[0].module_id === "sys" && !requests[0].include_details;
    });
    await panel.getByRole("button", { name: "应用及其他" }).waitFor();
    assert.equal(await charts.count(), 1);
    await charts.first().hover();
    await panel.getByText("游标", { exact: true }).waitFor();
    await dragZoom();
    await click("恢复范围");
    await click("深色");
    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForTimeout(300);
    assert.ok(await charts.first().evaluate((el) => el.clientWidth < 390));
    await page.setViewportSize({ width: 1400, height: 970 });
    await click("浅色");
    await page.waitForTimeout(1500);
    if (process.env.PILOTD_MEMORY_SCREEN) await panel.screenshot({ path: process.env.PILOTD_MEMORY_SCREEN });
    assert.ok(liveRequests >= 2);
    const setHidden = (hidden) => page.evaluate((value) => {
      Object.defineProperty(document, "hidden", { configurable: true, value });
      document.dispatchEvent(new Event("visibilitychange"));
    }, hidden);
    await setHidden(true);
    await page.waitForFunction(() => window.__PILOTD_APP__.getSubscription()?.view === "hidden");
    const paused = liveRequests;
    await page.waitForTimeout(1200);
    assert.equal(liveRequests, paused);
    await setHidden(false);
    await page.waitForRequest((req) => req.url().includes("memory=true"));

    // A legacy Agent still has total, used and swap gauges. Simulate a
    // transient failure on one window, then verify independent recovery.
    let fail = true;
    await page.route("**/history?**", async (route) => {
      const p = new URL(route.request().url()).searchParams;
      if (!p.get("metric_ids")?.includes("sys.mem.breakdown_bytes")) return route.continue();
      if (fail) {
        fail = false;
        return route.fulfill({ status: 503, json: { error: "history temporarily offline" } });
      }
      const response = await route.fetch();
      const data = await response.json();
      data.series = data.series.filter((s) => s.metric_id !== "sys.mem.breakdown_bytes");
      return route.fulfill({ json: data });
    });
    await click("历史四图");
    await panel.getByText(/旧版 Agent/).nth(2).waitFor();
    await click("重试");
    await panel.getByText(/旧版 Agent/).nth(3).waitFor();
    assert.equal(await panel.getByRole("button", { name: "应用及其他" }).count(), 0);
    // Exercise extrema and time weighting independently of host workload.
    await page.unroute("**/history?**");
    await page.route("**/history?**", (route) => {
      const params = new URL(route.request().url()).searchParams;
      const start = Number(params.get("start_ms"));
      const end = Number(params.get("end_ms"));
      const step = (end - start) / 8;
      const series = (metric_id, layer, values) => ({
        metric_id, labels_json: JSON.stringify(layer ? { layer } : {}),
        points: values.map((value, i) => ({
          bucket_start_ms: start + [0, 1, 6, 7][i] * step,
          weighted_mean: value, min_val: value * 0.5, max_val: value * 2,
          // The base gauges existed before the Agent upgrade.
          coverage_ratio: layer ? (i < 2 ? 0.25 : 0.75) : 1,
          covered_duration_ms: step * (layer ? (i < 2 ? 0.25 : 0.75) : 1),
        })),
      });
      return route.fulfill({ json: {
        start_ms: start, end_ms: end, granularity_ms: step, gaps: [], series: [
          series("sys.mem.total_bytes", null, [1000, 1000, 1100, 1100]),
          series("sys.mem.breakdown_bytes", "apps", [100, 100, 300, 300]),
          series("sys.mem.breakdown_bytes", "free", [900, 900, 700, 700]),
          series("sys.swap.total_bytes", null, [0, 0, 0, 0]),
          series("sys.swap.used_bytes", null, [0, 0, 0, 0]),
        ],
      } });
    });
    await click("历史四图");
    await panel.getByText("未启用 Swap").waitFor();
    await panel.getByText(/分层部分覆盖/).nth(3).waitFor();
    assert.equal(await panel.locator(".memory-strip span").count(), 12);
    const apps = panel.locator("tr").filter({ hasText: "应用及其他" });
    await apps.nth(3).waitFor();
    assert.deepEqual(await apps.first().locator("td").allTextContents(), ["300 B", "50 B", "250 B", "600 B"]);
    await charts.first().hover();
    await panel.getByText("无数据", { exact: true }).waitFor();
    await click("实时内存");
    await panel.getByRole("button", { name: "应用及其他" }).waitFor();
    await click("节点概览");
    const count = liveRequests;
    await page.waitForTimeout(1200);
    assert.equal(liveRequests, count);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
