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
    await click("终端排行");
    await click("192.0.2.2");
    await click("接收速率");
    const search = page.getByLabel("搜索对端 IP");
    await search.fill("198.51.");
    await click("198.51.100.2");
    await page.locator(".chart-host canvas").first().waitFor();
    assert.equal(await page.getByRole("button", { name: "192.0.2.1", exact: true }).count(), 0);
    await click("30 天历史排行");
    await click("1天");
    await page.getByText("24 小时 · 分钟均速").waitFor();
    await page.locator(".chart-host canvas").first().waitFor();
    await click("返回终端排行");
    await click("192.0.2.3");
    await click("198.51.100.2");
    await page.locator(".chart-host canvas").first().waitFor();
    await click("实时排行");
    await click("网络与拓扑");
    assert.deepEqual(errors, []);
    console.log("PASS LAN peers browser");
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
