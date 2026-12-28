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
    const mac = await page.evaluate(async url => (await (await fetch(url)).json()).rows.find(r => r.ips.includes("192.0.2.2")).mac, endpoint);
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
    const checkDevice = async () => {
      await page.getByText(/设备记录 \d+ 条/).waitFor();
      const row = page.locator(".traffic-row").filter({ hasText: "192.0.2.2" });
      assert.equal(await row.count(), 1);
      const text = await row.innerText();
      for (const value of ["192.0.2.3", "2001:db8::2", mac, "2.26 KiB", "3.66 KiB", "5.92 KiB"]) {
        assert(text.includes(value), text);
      }
    };
    await checkDevice();
    await page.setViewportSize({width:390,height:844});
    assert(await page.locator(".traffic-panel").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    await page.setViewportSize({width:1280,height:800});
    await page.getByText("设备身份与策略明细").click();
    await page.getByText("识别依据", { exact: true }).first().waitFor();
    const device = page.locator(".device-link").filter({hasText:"office-pc"});
    await device.hover();
    await page.locator(".device-facts").filter({hasText:mac}).first().waitFor();
    await device.click();
    await page.locator("button.traffic-path").filter({hasText:process.env.PILOTD_TEST_PPPOE === "1" ? "ppp0" : "wan0"}).click();
    await page.getByText("对端记录 2 条").waitFor();
    const peer = page.locator(".device-link").filter({hasText:"upstream.example"});
    await peer.focus();
    await page.keyboard.press("Shift+Tab");
    await page.keyboard.press("Tab");
    await page.getByText("反向 DNS", {exact:true}).waitFor();
    await page.keyboard.press("Escape");
    await page.setViewportSize({width:390,height:844});
    assert(await page.locator(".traffic-panel").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    if (process.env.PILOTD_SCREENSHOTS) await page.screenshot({path:process.env.PILOTD_SCREENSHOTS+"/mobile.png",fullPage:true});
    await page.setViewportSize({width:1280,height:800});
    await page.locator("button.traffic-path").filter({hasText:"设备合计"}).click();
    await page.getByText("对端记录 5 条").waitFor();
    if (process.env.PILOTD_SCREENSHOTS) await page.screenshot({path:process.env.PILOTD_SCREENSHOTS+"/desktop.png",fullPage:true});
    await click("接收速率");
    const search = page.getByLabel("搜索对端 IP");
    await search.fill("198.51.");
    await peer.click();
    await page.locator(".chart-host canvas").first().waitFor();
    assert.equal(await page.getByRole("button", { name: "192.0.2.1", exact: true }).count(), 0);
    await click("历史查询");
    await click("1天");
    await page.getByText("24 小时 · 按分钟统计").waitFor();
    await page.locator(".chart-host canvas").first().waitFor();
    await click("返回设备排行");
    await checkDevice();
    for (const days of [7, 30]) {
      await click(days + "天");
      await page.getByText(days + " 天 · 按小时统计").waitFor();
      await checkDevice();
    }
    await page.locator(".traffic-row .device-link").filter({hasText: "192.0.2.3"}).click();
    await peer.click();
    await page.locator(".chart-host canvas").first().waitFor();
    await click("实时监控");
    assert.equal(lookups, 1);
    await click("网络与拓扑");
    await click("拓扑概览");
    await page.getByRole("heading", { level: 1, name: "拓扑概览" }).waitFor();
    assert.deepEqual(errors, []);
    console.log("PASS LAN peers browser");
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
