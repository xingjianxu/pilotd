// Run before starting either Agent in the isolated monitors fixture.
const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const url = process.argv[2];
    await page.goto(url);

    const password = page.getByLabel("访问密码", { exact: true });
    await password.fill("wrong-fixture-password");
    await page.getByText("访问密码", { exact: true }).waitFor();
    await password.press("Enter");
    await page.getByRole("alert").getByText("密码错误", { exact: true }).waitFor();
    await password.fill("1");
    await password.press("Enter");

    const main = page.getByRole("main");
    await main.getByRole("heading", { level: 1, name: "多节点对比总览", exact: true }).waitFor();
    await page.waitForFunction(() => (window.__PILOTD_APP__?.getOverviewState().snapshotCount ?? 0) > 0);
    await main.getByText("等待首个节点接入", { exact: true }).waitFor();
    assert.equal(await main.locator(".chart-host").count(), 0);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 390);
    await main.getByRole("button", { name: "签发节点 Token", exact: true }).click();
    await page.waitForURL(url + "/tokens");
    await main.getByRole("heading", { level: 1, name: "节点 Token", exact: true }).waitFor();
    const resources = await page.evaluate(() => performance.getEntriesByType("resource").map(r => r.name));
    assert.equal(resources.some(url => /\/assets\/(NodeDetailPage|RemoteTerminal|xterm)-.*\.js$/.test(url)), false);
    assert.deepEqual(errors, []);
    console.log("Empty overview and login PASS");
  } finally {
    await browser.close();
  }
}

run().catch((error) => { console.error(error); process.exitCode = 1; });
