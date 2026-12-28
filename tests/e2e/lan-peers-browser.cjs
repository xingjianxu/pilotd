const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    const click = name => page.getByRole("button", { name, exact: true }).click();
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    if (process.env.PILOTD_TEST_PPPOE === "ambiguous") {
      await click("内网设备");
      await page.getByText(/未确定内网观测接口.*tc_lan_ifaces.*tc_wan_ifaces/).waitFor({timeout: 20000});
      await click("历史查询");
      await click("1天");
      await page.getByText(/未确定内网观测接口/).waitFor({state: "hidden"});
      assert.deepEqual(errors, []);
      return;
    }
    // Use the observed MAC in the simulated lease. Traffic comes from the actual Agent.
    const endpoint = "/api/v1/nodes/dev-local/lan_clients/peers";
    const realDevice = await page.evaluate(async url => (await (await fetch(url)).json()).rows
      .find(r => r.ips.includes("192.0.2.2")), endpoint);
    const { mac } = realDevice;
    await page.route("**/dhcp", route => route.fulfill({ json: {
      leases: [{ ip: "192.0.2.2", hostname: "office-pc", mac, expires_at_secs: 0 }],
    } }));
    let lookups = 0;
    await page.route("**/network/names?*", route => {
      if (new URL(route.request().url()).searchParams.get("ips").includes("198.51.100.2")) lookups++;
      return route.fulfill({ json: { "198.51.100.2": "upstream.example" } });
    });
    await click("内网设备");
    await page.getByRole("heading", { name: "内网设备流量排行" }).waitFor();
    const ranking = page.getByRole("region", { name: "内网设备流量排行" });
    const detail = page.locator(".lan-device-layout");
    const breadcrumbs = page.getByRole("navigation", { name: "Breadcrumb" });
    const crumb = breadcrumbs.getByRole("link", { name: "内网设备", exact: true });
    const checkDevice = async () => {
      await ranking.getByText(/设备记录 \d+ 条/).waitFor();
      const row = ranking.locator(".traffic-row").filter({ hasText: "192.0.2.2" });
      assert.equal(await row.count(), 1);
      const text = await row.innerText();
      for (const value of ["192.0.2.3", "2001:db8::2", mac, "2.26 KiB", "3.66 KiB", "5.92 KiB"]) {
        assert(text.includes(value), text);
      }
    };
    await checkDevice();
    await page.setViewportSize({ width: 390, height: 844 });
    assert(await ranking.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.getByRole("button", { name: "设备身份与策略明细" }).click();
    await page.getByText("识别依据", { exact: true }).first().waitFor();
    const device = ranking.locator(".device-link").filter({ hasText: "office-pc" });
    await device.hover();
    await page.locator(".device-facts").filter({ hasText: mac }).first().waitFor();
    await device.click();
    await detail.getByRole("heading", { level: 1, name: "office-pc" }).waitFor();
    assert.equal(await detail.getByRole("button", { name: "返回设备排行", exact: true }).count(), 0);
    const deviceUrl = new URL(page.url());
    assert.equal(deviceUrl.pathname, "/nodes/dev-local/clients/device");
    assert.equal(deviceUrl.searchParams.get("mac"), mac);
    assert.equal(await breadcrumbs.locator('[aria-current="page"]').innerText(), "office-pc");
    assert.equal(await crumb.getAttribute("href"), "/nodes/dev-local/clients");
    assert.equal(await breadcrumbs.getByRole("link", { name: "返回总览" }).getAttribute("href"), "/");
    assert.equal(await breadcrumbs.getByRole("link", { name: "dev-local" }).getAttribute("href"), "/nodes/dev-local/metrics");
    await detail.getByText("对端记录 5 条").waitFor();

    const wan = process.env.PILOTD_TEST_PPPOE === "1" ? "ppp0" : "wan0";
    await click(wan);
    await detail.getByText("对端记录 2 条").waitFor();
    for (const value of ["2.26 KiB", "3.66 KiB"]) {
      await detail.locator(".lan-device-metrics").getByText(value, { exact: true }).waitFor();
    }
    const peer = detail.locator(".device-link").filter({ hasText: "upstream.example" });
    await peer.hover();
    await page.getByText("反向 DNS", { exact: true }).waitFor();
    await page.keyboard.press("Escape");
    await peer.click();
    await detail.locator(".chart-host canvas").first().waitFor();
    assert.equal(await peer.getAttribute("aria-expanded"), "true");
    assert.equal(await peer.locator("xpath=ancestor::tr/following-sibling::tr[1]").getByText("对端通信速率").count(), 1);
    await page.setViewportSize({ width: 390, height: 844 });
    await crumb.waitFor();
    assert(await detail.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    assert(await page.locator("#console-content").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    await detail.locator(".chart-host canvas").first().waitFor();
    if (process.env.PILOTD_SCREENSHOTS) {
      await page.screenshot({ path: process.env.PILOTD_SCREENSHOTS + "/mobile.png", fullPage: true });
    }
    await crumb.click();
    await ranking.waitFor();
    await device.click();
    await page.setViewportSize({ width: 1280, height: 800 });
    await detail.getByText("对端记录 5 条").waitFor();
    await click("接收速率");
    const search = detail.getByLabel("搜索对端 IP");
    await search.fill("invalid-peer");
    await detail.getByText("没有匹配的对端").waitFor();
    await search.fill("198.51.");
    await peer.click();
    await detail.locator(".chart-host canvas").first().waitFor();
    assert.equal(await detail.getByRole("button", { name: "192.0.2.1", exact: true }).count(), 0);

    await click("历史查询");
    for (const days of [1, 7, 30]) {
      await click(days + "天");
      await detail.getByText(days === 1 ? "24 小时 · 按分钟统计" : days + " 天 · 按小时统计").waitFor();
      await detail.locator(".chart-host canvas").first().waitFor();
      assert.equal(await peer.getAttribute("aria-expanded"), "true");
      assert.equal(new URL(page.url()).searchParams.get("days"), String(days));
      assert.equal(await detail.getByRole("group", { name: "按转发接口筛选" }).count(), 0);
    }
    const historicalUrl = page.url();
    await page.goBack();
    await checkDevice();
    assert.equal(await page.getByRole("button", { name: "实时监控", exact: true }).getAttribute("aria-pressed"), "true");
    await page.goForward();
    assert.equal(page.url(), historicalUrl);
    assert.equal(lookups, 1);
    await page.reload({ waitUntil: "domcontentloaded" });
    await detail.getByText("30 天 · 按小时统计").waitFor();
    await detail.getByText("对端记录 5 条").waitFor();
    assert.equal(await detail.locator(".chart-host canvas").count(), 0);
    await crumb.click();
    await checkDevice();

    // Exercise the same ranking with a second server page while keeping the
    // device detail and its measurements on the isolated Agent's real API.
    const rankingRequest = /\/lan_clients\/peers\?[^/]*$/;
    await page.route(rankingRequest, async route => {
      const request = new URL(route.request().url());
      if (request.searchParams.has("mac")) return route.fallback();
      const response = await route.fetch();
      const body = await response.json();
      if (request.searchParams.get("offset") === "50") body.rows = [realDevice, ...Array.from({ length: 30 }, (_, index) => ({
        ...realDevice, mac: "unknown", hostname: "", ip: "192.0.2." + (index + 10), ips: ["192.0.2." + (index + 10)],
      }))];
      body.total = 81;
      await route.fulfill({ response, json: body });
    });
    await ranking.getByRole("button", { name: "发送量", exact: true }).click();
    await ranking.getByRole("button", { name: "下一页", exact: true }).click();
    await ranking.getByText("第 2 页").waitFor();
    await device.waitFor();
    const scroll = await ranking.evaluate(el => {
      document.getElementById("console-content").scrollTop = 200;
      return document.getElementById("console-content").scrollTop;
    });
    assert(scroll > 0);
    // The row link is above the scrolled viewport, so activate it by keyboard
    // after focusing it without allowing Chromium to adjust the scroll.
    await device.evaluate(el => el.focus({ preventScroll: true }));
    await page.keyboard.press("Enter");
    await detail.getByRole("heading", { level: 1, name: "office-pc" }).waitFor();
    await crumb.click();
    await ranking.getByText("第 2 页").waitFor();
    assert.equal(await ranking.getByRole("columnheader", { name: "发送量" }).getAttribute("aria-sort"), "descending");
    assert.equal(await device.evaluate(el => document.activeElement === el), true);
    assert.equal(await page.locator("#console-content").evaluate(el => el.scrollTop), scroll);
    await page.unroute(rankingRequest);
    await click("上一页");

    await device.click();
    await detail.getByText("对端记录 5 条").waitFor();
    await peer.click();
    await detail.locator(".chart-host canvas").first().waitFor();
    if (process.env.PILOTD_SCREENSHOTS) {
      await page.setViewportSize({ width: 1440, height: 980 });
      await page.screenshot({ path: process.env.PILOTD_SCREENSHOTS + "/desktop.png", fullPage: true });
    }
    assert.equal(lookups, 2);
    await breadcrumbs.getByRole("link", { name: "dev-local" }).click();
    await page.getByRole("heading", { level: 1, name: "节点概览" }).waitFor();
    await click("内网设备");
    await device.click();
    await breadcrumbs.getByRole("link", { name: "返回总览" }).click();
    await page.getByRole("heading", { name: "多节点对比总览", exact: true }).waitFor();

    const unseen = new URL(deviceUrl);
    unseen.search = new URLSearchParams({ mac: "unknown", scope: "not-observed", ip: "192.0.2.250", days: "1" });
    await page.goto(unseen.href, { waitUntil: "domcontentloaded" });
    await detail.getByText("所选区间暂无设备采样").waitFor();
    assert.equal(await detail.getByRole("heading", { level: 1 }).innerText(), "192.0.2.250");
    const historyRequest = /\/lan_clients\/peers\/history\?/;
    await page.route(historyRequest, route => route.fulfill({ status: 503, json: {} }));
    await click("7天");
    await detail.getByText("暂时无法读取通信流量").waitFor();
    assert.equal(await detail.getByText("所选区间暂无设备采样").count(), 0);
    await page.unroute(historyRequest);
    await crumb.click();
    await ranking.waitFor();
    await breadcrumbs.getByRole("link", { name: "返回总览" }).click();
    await click("dev-local");
    await click("网络与拓扑");
    await click("拓扑概览");
    await page.getByRole("heading", { level: 1, name: "拓扑概览" }).waitFor();
    assert.deepEqual(errors, []);
    console.log("PASS LAN peers browser");
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
