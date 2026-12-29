// Run only against the isolated monitors fixture.
const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function checkNetworkCharts(page) {
  const nodeId = "dev-local";
  const firstIface = 'test"lan';
  const secondIface = "test-wan";
  const now = Date.now() + 5000;
  const main = page.getByRole("main");
  const { node, storage } = await page.evaluate((id) => {
    const state = window.__PILOTD_APP__.getOverviewState();
    return { node: state.nodes.find((entry) => entry.node_id === id), storage: state.storage };
  }, nodeId);
  assert.ok(node);
  assert.ok(storage);
  const point = (ts_ms, value) => ({ ts_ms, value, quality: "ok", provisional: false });
  const rate = { value: 1024, quality: "ok", collected_at_ms: now, provisional: false };
  const nodeWithInterface = (iface) => ({
    ...node, available_ifaces: [firstIface, secondIface],
    primary_net_if: iface === null ? null : {
      iface, operstate: "up", rx_bytes_per_sec: rate, tx_bytes_per_sec: rate,
    },
  });
  const series = (primary_iface, sample) => ({
    node_id: nodeId, primary_iface, cpu: [], softirq: [],
    net_rx: sample ? [sample] : [], net_tx: sample ? [sample] : [],
  });
  let socket;
  await page.routeWebSocket("**/api/v1/ws", (ws) => { socket = ws; });
  await page.evaluate(() => window.__PILOTD_APP__.reconnectWs());
  await page.waitForFunction(() => window.__PILOTD_APP__.getWsState() === "connected");
  const snapshot = (points) => socket.send(JSON.stringify({
    type: "snapshot", snapshot: {
      server_time_ms: now, storage,
      nodes: [nodeWithInterface(points.primary_iface)], series: [points],
    },
  }));
  const delta = (points) => socket.send(JSON.stringify({
    type: "delta", server_time_ms: now, storage,
    node: nodeWithInterface(points.primary_iface), points,
  }));
  const overview = main.getByRole("region", { name: "主网卡吞吐" });
  const readouts = (chart) => chart.locator(".chart-panel-series dd");
  const first = point(now - 1000, 1024);
  snapshot({ ...series(firstIface, first), cpu: [point(now, 42)], softirq: [point(now, 8)] });
  await overview.getByText(`主网卡: ${firstIface}`, { exact: true }).waitFor();
  const second = point(now, 2048);
  delta(series(secondIface, second));
  await overview.getByText(`主网卡: ${secondIface}`, { exact: true }).waitFor();
  const afterSwitch = await page.evaluate(id => window.__PILOTD_APP__.getOverviewState().seriesByNode[id], nodeId);
  assert.deepEqual(afterSwitch.net_rx, [second]);
  assert.deepEqual(afterSwitch.net_tx, [second]);
  assert.equal(afterSwitch.cpu.at(-1).value, 42);
  assert.equal(afterSwitch.softirq.at(-1).value, 8);
  snapshot(series(null));
  await overview.getByText("主网卡: —", { exact: true }).waitFor();
  assert.deepEqual(await readouts(overview).allTextContents(), ["—", "—"]);

  // Only the first interface has history and only in its receive direction.
  await page.route("**/api/v1/nodes/dev-local/series?**", route => route.abort());
  const historySeries = (iface, direction, value) => ({
    metric_id: `net_if.${direction}_bytes_rate`, labels_json: JSON.stringify({ iface }),
    points: [{ bucket_start_ms: now - 30_000, sample_count: 1, effective_rate_per_sec: value }],
  });
  await page.route("**/api/v1/nodes/dev-local/history?**", route => route.fulfill({ json: {
    source_tier: "test", granularity_ms: 30_000, gaps: [],
    series: [
      historySeries("old-iface", "rx", 8192),
      historySeries("old-iface", "tx", 4096),
      historySeries(firstIface, "rx", 1024),
    ],
  } }));
  await main.getByRole("button", { name: nodeId, exact: true }).click();
  await main.getByRole("button", { name: "历史查询", exact: true }).click();
  await main.getByText("数据源 test", { exact: true }).waitFor();
  const history = main.getByRole("region", { name: "接口吞吐" });
  await history.getByText("1 KiB/s", { exact: true }).waitFor();
  assert.deepEqual(await readouts(history).allTextContents(), ["—", "1 KiB/s"]);
  await main.getByLabel("选择网络接口").selectOption(secondIface);
  await history.getByText(secondIface, { exact: true }).waitFor();
  assert.deepEqual(await readouts(history).allTextContents(), ["—", "—"]);
}

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true, colorScheme: "dark" });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const breadcrumb = page.getByRole("navigation", { name: "面包屑导航" });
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
        [...document.querySelectorAll("html, body, header, main, .page-stack")]
          .filter((el) => el.scrollWidth > el.clientWidth + 1)
          .map((el) => [el.tagName, el.scrollWidth, el.clientWidth]));
      assert.deepEqual(overflow, [], `${title} @ ${page.viewportSize().width}px`);
    };
    const demands = () => page.evaluate(() =>
      window.__PILOTD_APP__.getSubscription().requests.map((r) => r.module_id));
    const subscription = (view, modules) => page.waitForFunction(({ view, modules }) => {
      const sub = window.__PILOTD_APP__?.getSubscription();
      return sub?.view === view &&
        JSON.stringify(sub.requests.map((r) => r.module_id)) === JSON.stringify(modules);
    }, { view, modules });
    const history = main.getByRole("button", { name: "历史查询", exact: true });
    const realtime = main.getByRole("button", { name: "实时监控", exact: true });
    const checkLiveOnly = async (modules) => {
      await history.waitFor({ state: "hidden" });
      await realtime.waitFor({ state: "hidden" });
      await subscription("detail", modules);
    };
    await resize(1920);
    for (const path of ["/nodes/test.example/missing.js", "/assets/missing.js", "/api/missing"]) {
      assert.equal((await page.request.get(process.argv[2] + path)).status(), 404);
    }
    // A tab can still reference an old chunk after a Hub upgrade.
    const detailScript = "**/assets/NodeDetailPage-*.js";
    await page.route(detailScript, route => route.abort());
    await page.goto(process.argv[2] + "/nodes/dev-local/flows");
    await page.getByPlaceholder("输入访问密码").fill("1");
    await button("登录").click();
    await page.getByRole("alert").filter({ hasText: "节点详情加载失败" }).waitFor();
    await subscription("detail", []);
    await page.unroute(detailScript);
    await page.reload();
    await subscription("detail", ["sys", "net_if", "conntrack"]);
    await page.goto(process.argv[2] + "/nodes/dev-local/memory");
    await checkPage("内存");
    checkPath("/nodes/dev-local/memory");
    await button("浅色").waitFor();
    assert.equal(await page.evaluate(() => localStorage.getItem("pilotd.theme")), null);
    await page.emulateMedia({ colorScheme: "light" });
    await button("深色").waitFor();
    await page.getByLabel("返回总览").click();
    await checkPage("多节点对比总览");
    checkPath("/");
    const header = page.locator(".console-header");
    const ws = header.getByTestId("ws-state-tag").filter({ hasText: "WS 已连接" });
    const storage = header.getByText(/^SQLite /);
    const checkHeaderStatus = async (lastStatus) => {
      await ws.waitFor();
      await lastStatus.waitFor();
      const statusBox = await lastStatus.boundingBox();
      const themeBox = await header.getByRole("button", { name: "深色" }).boundingBox();
      const gap = themeBox.x - (statusBox.x + statusBox.width);
      assert.ok(gap >= 0 && gap <= 24, `Status to theme button gap: ${gap}px`);
    };
    await checkHeaderStatus(storage);
    const nodes = main.getByRole("region", { name: "节点列表" });
    const nodeName = (id) => nodes.getByRole("button", { name: id, exact: true });
    await nodeName(secondId).waitFor();
    await checkPage("多节点对比总览");
    assert.equal(await nodes.getByRole("listitem").count(), 2);
    for (const id of ["dev-local", secondId]) {
      const row = nodes.getByRole("listitem").filter({ has: button(id) });
      await row.getByText("在线", { exact: true }).waitFor();
      assert.match(await row.textContent(), /CPU 使用率/);
      assert.match(await row.textContent(), /MEM 占用率/);
      assert.equal(await row.getByRole("button").count(), 1);
    }
    await main.getByLabel("趋势节点").selectOption(secondId);
    await main.getByText(`节点: ${secondId}`, { exact: true }).first().waitFor();
    await nodes.getByRole("listitem").filter({ has: button(secondId) })
      .getByText("当前趋势", { exact: true }).waitFor();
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
    const cpuHistory = await page.request.get(process.argv[2] + "/api/v1/nodes/" +
      encodeURIComponent(secondId) + "/history?metric_ids=sys.cpu.utilization&start_ms=" +
      (now - 60_000) + "&end_ms=" + (now + 1000));
    assert.equal(cpuHistory.status(), 200);
    const data = await cpuHistory.json();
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
    await breadcrumb.getByRole("link", { name: "返回总览" }).click();
    await checkPage("多节点对比总览");
    await breadcrumb.getByRole("button", { name: "多节点总览，切换页面" }).click();
    await page.getByRole("menuitem", { name: "节点配置", exact: true }).click();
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
    const network = button("网络与拓扑");
    assert.equal(await network.getAttribute("aria-expanded"), "false");
    await network.press("Enter");
    checkPath("/nodes/dev-local/memory");
    await button("拓扑概览").click();
    await checkPage("拓扑概览");
    checkPath("/nodes/dev-local/topology");
    await button("WireGuard").click();
    await checkPage("WireGuard");
    checkPath("/nodes/dev-local/wireguard");
    await page.reload();
    await checkPage("WireGuard");
    assert.equal(await network.getAttribute("aria-expanded"), "true");
    assert.equal(await button("WireGuard").getAttribute("aria-current"), "page");
    assert.equal(await breadcrumb.locator('[aria-current="page"]').innerText(), "WireGuard");
    await breadcrumb.getByRole("button", { name: "浏览网络与拓扑", exact: true }).press("Enter");
    await page.getByRole("menuitem", { name: "拓扑概览", exact: true }).press("Enter");
    await checkPage("拓扑概览");
    checkPath("/nodes/dev-local/topology");
    await page.goBack();
    await checkPage("WireGuard");
    await page.goForward();
    await checkPage("拓扑概览");
    await breadcrumb.getByRole("link", { name: "dev-local", exact: true }).click();
    await checkPage("节点概览");
    checkPath("/nodes/dev-local/metrics");
    await page.goto(process.argv[2] + "/nodes/dev-local/topology#wireguard");
    await checkPage("WireGuard");
    checkPath("/nodes/dev-local/wireguard");
    assert.equal(new URL(page.url()).hash, "");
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
    await network.press("Enter");
    await button("WireGuard").press("Enter");
    await checkPage("WireGuard");
    await checkLiveOnly([]);
    await button("WireGuard").waitFor({ state: "hidden" });
    await button("节点概览").click();
    await page.getByLabel("CPU 视图").selectOption("cores");
    await history.click();
    await page.getByLabel("CPU 视图").waitFor({ state: "hidden" });
    await subscription("history", []);

    // Navigating from a time range into a live view should change the wire
    // requests and the controls together. Agent diagnostics polls over HTTP.
    const agentQuery = page.waitForRequest((request) =>
      new URL(request.url()).pathname.endsWith("/nodes/dev-local/processes") &&
      request.method() === "POST" && request.postDataJSON()?.scope === "agent");
    await button("Agent 诊断").click();
    await checkPage("Agent 诊断");
    await checkLiveOnly([]);
    await agentQuery;

    await button("节点概览").click();
    await history.click();
    await subscription("history", []);
    await button("实时连接明细").click();
    await checkPage("实时连接明细");
    await checkLiveOnly(["sys", "net_if", "conntrack"]);
    checkPath("/nodes/dev-local/flows");
    await page.goBack();
    await checkPage("节点概览");
    await realtime.click();
    await subscription("detail", ["sys", "net_if"]);
    await page.goForward();
    await checkPage("实时连接明细");
    await checkLiveOnly(["sys", "net_if", "conntrack"]);
    await button("暂停明细").click();
    await button("恢复明细").waitFor();
    assert.deepEqual(await demands(), ["sys", "net_if"]);
    await resize(390);
    await checkHeaderStatus(ws);
    const navigate = async (name, title = name) => {
      await button("打开导航").click();
      if (["拓扑概览", "WireGuard"].includes(name) && await network.getAttribute("aria-expanded") === "false") {
        await network.click();
      }
      await nav.getByRole("button", { name, exact: true }).click();
      await nav.waitFor({ state: "hidden" });
      await checkPage(title);
    };
    await breadcrumb.getByRole("button", { name: "浏览网络", exact: true }).click();
    await page.getByRole("menuitem", { name: "DHCP", exact: true }).click();
    await checkPage("DHCP");
    checkPath("/nodes/dev-local/dhcp");
    await breadcrumb.getByRole("link", { name: "dev-local", exact: true }).click();
    await checkPage("节点概览");
    await button("深色").click();
    await button("浅色").waitFor();
    assert.equal(await page.evaluate(() => localStorage.getItem("pilotd.theme")), "dark");
    await page.reload();
    await checkPage("节点概览");
    // System remains light. Reload should restore the explicit dark choice.
    await button("浅色").waitFor();
    await main.locator(".chart-host").first().waitFor();
    assert.equal(await main.locator(".charts-grid").first().evaluate((el) =>
      getComputedStyle(el).gridTemplateColumns.split(" ").length), 1);
    for (const name of [
      "内存", "磁盘 I/O", "资源压力 PSI", "硬件健康", "硬件资产", "磁盘", "监听端口", "实时连接明细", "内网设备", "域名流量",
      "拓扑概览", "WireGuard", "DHCP", "进程管理", "系统服务", "系统日志", "用户与登录", "Agent 诊断", "远程终端", "Shell",
    ]) {
      await navigate(name);
      assert.equal(await page.getByLabel("CPU 视图").count(), 0);
      const hasHistory = ["磁盘 I/O", "资源压力 PSI", "硬件健康", "内网设备", "域名流量"].includes(name);
      assert.equal(await history.count(), hasHistory ? 1 : 0, name);
      for (const width of [1024, 1440]) {
        await resize(width);
        await checkPage(name);
      }
      await resize(390);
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
    await checkNetworkCharts(page);
    await page.goto(process.argv[2] + "/tokens");
    await checkPage("节点 Token");
    await button("登出").click();
    await button("登录").waitFor();
    checkPath("/");
    assert.deepEqual(errors, []);
    console.log("Console layout, navigation and detail chunk recovery PASS");
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
