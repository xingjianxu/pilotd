const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const [, , url, ip, mac, name, client] = process.argv;
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(15000);
    const errors = [];
    const methods = [];
    const isDhcp = (req) => req.url().endsWith("/dhcp");
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (req) => { if (isDhcp(req)) methods.push(req.method()); });
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    await page.goto(url);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    assert.equal(methods.length, 0);
    await click("DHCP");
    const panel = page.getByLabel("节点 DHCP 租约", { exact: true });
    const search = panel.getByLabel("搜索 DHCP 租约");
    for (const value of [ip, mac, name, client]) {
      await panel.getByText(value, { exact: true }).first().waitFor();
      await search.fill(value.toUpperCase());
      await panel.getByText(name, { exact: true }).first().waitFor();
    }
    await search.fill("absent-device");
    await panel.getByText("没有符合搜索条件的租约").waitFor();
    await search.fill("");
    await Promise.all([page.waitForResponse(isDhcp), click("刷新租约")]);
    const auto = await page.waitForResponse(isDhcp);
    assert.equal(auto.status(), 200);
    assert.ok(methods.length >= 3 && methods.every((m) => m === "GET"));
    await click("系统服务");
    const count = methods.length;
    await page.waitForTimeout(10500);
    assert.equal(methods.length, count);
    assert.deepEqual(errors, []);
    assert.equal(await page.evaluate((host) =>
      JSON.stringify([localStorage, sessionStorage]).includes(host), name), false);
    console.log("DHCP browser E2E PASS");
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
