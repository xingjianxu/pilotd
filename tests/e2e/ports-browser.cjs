const assert = require("node:assert/strict");
const fs = require("node:fs");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function checkPortAlignment(row, label) {
  const { left, offset } = await row.evaluate((row) => {
    const port = row.cells[0].querySelector("strong").getBoundingClientRect();
    const protocolText = document.createRange();
    protocolText.selectNodeContents(row.cells[1]);
    const protocol = protocolText.getBoundingClientRect();
    return { left: port.left, offset: port.top + port.height / 2 - (protocol.top + protocol.height / 2) };
  });
  assert.ok(Math.abs(offset) <= 2, `${label}: port is ${offset}px from the protocol's vertical center`);
  return left;
}

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    page.setDefaultTimeout(12000);
    const errors = [];
    let reads = 0;
    const isPorts = (r) => r.url().endsWith("/api/v1/nodes/dev-local/ports");
    page.on("pageerror", (e) => errors.push(e.message));
    page.on("request", (r) => {
      if (isPorts(r)) {
        reads++;
        assert.equal(r.method(), "GET");
      }
    });
    const button = (name) => page.getByRole("button", { name, exact: true });
    const panel = page.getByRole("region", { name: "节点监听端口" });
    const noReads = async () => {
      const count = reads;
      await page.waitForTimeout(5400);
      assert.equal(reads, count);
    };
    const hidden = (value) => page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
      document.dispatchEvent(new Event("visibilitychange"));
    }, value);
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await button("登录").click();
    await button("dev-local").click();
    assert.equal(reads, 0);
    const [response] = await Promise.all([page.waitForResponse(isPorts), button("监听端口").click()]);
    assert.equal(response.status(), 200);
    assert.equal(response.headers()["cache-control"], "no-store");
    const data = await response.json();
    const tcp = data.endpoints.find((row) => row.address === "127.91.82.73");
    const owner = tcp.owners[1];
    const processButton = button(`${owner.name} · ${owner.pid}`);
    const exact = (text) => panel.getByText(text, { exact: true });
    await exact("绑定 4").waitFor();
    await exact("端口 3").waitFor();
    await exact("TCP 2").waitFor();
    await exact("UDP 2").waitFor();
    assert.equal(await button("历史查询").count(), 0);
    assert.equal(await exact("新增").count(), 0);
    const search = panel.getByLabel("搜索监听端口");
    const view = panel.getByLabel("端口视图");
    const expand = button("展开端口 38181");
    const collapse = button("收起端口 38181");
    const summary = panel.getByRole("row").filter({ has: expand });
    await summary.getByText("TCP、UDP", { exact: true }).waitFor();
    await summary.getByText("混合", { exact: true }).waitFor();
    assert.equal(await exact("TCP 监听").count(), 1);
    assert.equal(await processButton.count(), 0);
    const single = panel.getByRole("row").filter({ has: page.getByText("38182", { exact: true }) });
    await checkPortAlignment(summary, "collapsed port group");
    const singleLeft = await checkPortAlignment(single, "single binding");
    await expand.click();
    await processButton.waitFor();
    const binding = panel.getByRole("row").filter({ has: processButton });
    const bindingLeft = await checkPortAlignment(binding, "expanded binding");
    assert.ok(bindingLeft > singleLeft, "expanded binding keeps its horizontal indent");
    await page.waitForResponse(isPorts);
    assert.equal(await collapse.getAttribute("aria-expanded"), "true");
    await collapse.click();
    await search.fill("38181");
    await collapse.waitFor();
    await exact("UDP 绑定").waitFor();
    await panel.getByLabel("端口协议").selectOption("tcp");
    await processButton.waitFor();
    assert.equal(await exact("UDP 绑定").count(), 0);
    await search.fill("");
    await panel.getByLabel("端口协议").selectOption("");
    await panel.getByLabel("端口排序").selectOption("desc");
    await view.selectOption("flat");
    await expand.or(collapse).waitFor({ state: "hidden" });
    await checkPortAlignment(binding, "flat binding");
    await view.selectOption("grouped");
    await page.setViewportSize({ width: 390, height: 844 });
    const mobile = panel.locator(".compact-list > li");
    await expand.waitFor();
    assert.equal(await mobile.count(), 3);
    await expand.click();
    await mobile.filter({ has: collapse }).getByText("UDP 绑定", { exact: true }).waitFor();
    await view.selectOption("flat");
    await mobile.first().getByText("UDP · 38183").waitFor();
    assert.equal(await mobile.count(), 4);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await view.selectOption("grouped");
    await collapse.waitFor();
    await page.setViewportSize({ width: 1440, height: 900 });
    await collapse.waitFor();
    const extra = process.argv[3] + "/extra";
    fs.writeFileSync(extra, "");
    await exact("新增").waitFor();
    await button("暂停刷新").click();
    fs.unlinkSync(extra);
    await noReads();
    await exact("38185").waitFor();
    await button("恢复刷新").click();
    await exact("已消失").waitFor();
    await panel.getByLabel("端口变化").selectOption("gone");
    assert.equal(await panel.locator(".port-owner button").count(), 0);
    await panel.getByLabel("端口变化").selectOption("");
    await hidden(true);
    await noReads();
    await hidden(false);
    await expand.click();
    await processButton.waitFor();
    assert.equal(await exact("已消失").count(), 0);
    assert.ok(await page.evaluate(() => !JSON.stringify([localStorage, sessionStorage]).includes("pd-port-fixture")));
    await processButton.click();
    await page.locator("#process-details h3").getByText(owner.name).waitFor();
    await noReads();

    // Deterministic edge cases that cannot be forced by a local listener alone.
    let next = data;
    await page.route("**/api/v1/nodes/dev-local/ports", (route) => route.fulfill({ json: next }));
    await button("监听端口").click();
    await exact("绑定 4").waitFor();
    next = {
      ...data,
      endpoints: [...data.endpoints.filter((row) => row.port !== 38181 || row.protocol !== "udp"),
        { ...tcp, ifindex: 7 }],
    };
    await button("刷新端口").click();
    await exact("新增 1").waitFor();
    await exact("消失 1").waitFor();
    await exact("端口 3").waitFor();
    await exact("绑定 4").waitFor();
    const changedGroup = panel.getByRole("row").filter({ has: page.getByText("新增 1", { exact: true }) });
    await checkPortAlignment(changedGroup, "port group with change badges");
    await panel.getByLabel("端口变化").selectOption("gone");
    await exact("已消失").waitFor();
    assert.equal(await panel.locator(".port-owner button").count(), 0);
    await panel.getByLabel("端口变化").selectOption("");
    next = { ...data, partial: true, endpoints: [] };
    await button("刷新端口").click();
    await panel.getByText(/端口采集不完整/).waitFor();
    assert.equal(await exact("已消失").count(), 0);
    next = { ...data, endpoints: [{ ...tcp, owners: [{ ...owner, start_ticks: "0", unit: "example.service" }] }] };
    await button("刷新端口").click();
    await button("example.service").waitFor();
    assert.equal(await exact("新增").count(), 0);
    await processButton.click();
    await page.getByText(/未找到端口对应的原进程实例/).waitFor();
    assert.equal(await page.locator("#process-details").count(), 0);
    await button("监听端口").click();
    await button("example.service").click();
    await page.getByLabel("搜索服务名称").waitFor();
    assert.equal(await page.getByLabel("搜索服务名称").inputValue(), "example.service");
    assert.deepEqual(errors, []);
    console.log("Ports browser E2E PASS");
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
