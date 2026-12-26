const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(12000);
    const errors = [];
    const requests = [];
    page.on("pageerror", (err) => errors.push(err.message));
    page.on("request", (req) => {
      if (req.url().includes("/monitors/")) requests.push(req.url());
    });
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    await click("切换节点");
    await page.getByRole("listbox").getByRole("option", { name: /dev-local/ }).waitFor();
    assert.equal(await page.getByRole("listbox").getByRole("option").count(), 2);
    await page.getByRole("listbox").getByRole("option", { name: "多节点总览" }).click();
    await click("dev-local");
    for (const [id, name, text] of [
      ["disk-io", "磁盘 I/O", "读写吞吐"],
      ["psi", "资源压力 PSI", "1.25%"],
      ["hardware", "硬件健康", "42.5 °C"],
    ]) {
      await click(name);
      const panel = page.getByRole("region", { name, exact: true });
      await panel.getByText(text, { exact: false }).first().waitFor();
      await panel.locator(".u-over").first().waitFor();
      if (id === "psi") {
        assert.equal(await panel.getByText("全部非空闲任务（full）").count(), 0);
        await panel.getByRole("button", { name: "内存" }).click();
        await panel.getByText("0.12%").waitFor();
        await panel.getByText("0.00%").waitFor();
      }
      if (id === "hardware") {
        await panel.getByText(/紧急上限 105.0 °C/).waitFor();
        await panel.getByText(/最新采样告警/).waitFor();
        const select = panel.getByRole("combobox");
        await select.selectOption({ index: 0 });
        await panel.getByText("采样值 0 RPM").waitFor();
      }
      assert.ok(requests.at(-1).endsWith("/monitors/" + id));
      const sub = await page.evaluate(() => window.__PILOTD_APP__.getSubscription());
      assert.deepEqual(sub.requests.map((r) => r.module_id), ["sys"]);
      assert.equal(sub.requests[0].include_details, false);
      await click("1小时");
      await panel.getByText(/历史 · 每/).waitFor();
      if (id === "hardware") {
        await panel.getByRole("combobox").selectOption({ index: 1 });
        await panel.getByText(/时段内告警/).waitFor();
      }
      await panel.locator(".u-over").first().waitFor();
      if (id === "disk-io") {
        const select = panel.getByRole("combobox");
        const other = (await select.inputValue()).startsWith("vda") ? "vdb" : "vda";
        const response = page.waitForResponse((res) => {
          const url = new URL(res.url());
          return url.pathname.endsWith("/history") && url.searchParams.get("labels_json")?.includes(other);
        });
        await select.selectOption({ index: other === "vda" ? 0 : 1 });
        const data = await (await response).json();
        assert.ok(data.series.every((s) => JSON.parse(s.labels_json).device === other));
      }
      await page.waitForFunction(() => window.__PILOTD_APP__.getSubscription()?.view === "history");
      const paused = requests.length;
      await page.waitForTimeout(1200);
      assert.equal(requests.length, paused);
      await click("实时图表");
      await panel.getByText(/采样 \d/).waitFor();
      await click("节点概览");
      const left = requests.length;
      await page.waitForTimeout(1200);
      assert.equal(requests.length, left);
    }
    // A node without this collector has no readings to display.
    await page.route("**/monitors/disk-io", (route) => route.fulfill({ json: {
      series: [], timestamps_ms: [], intervals_ms: [], server_time_ms: Date.now(),
      provisional: false, truncated: false,
    } }));
    await click("磁盘 I/O");
    await page.getByText(/暂无数据，请检查时间范围/).waitFor();
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
