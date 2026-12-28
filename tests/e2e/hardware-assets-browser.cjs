const assert = require("node:assert/strict");
const fs = require("node:fs");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    page.setDefaultTimeout(12000);
    const errors = [];
    const api = (r) => r.url().endsWith("/api/v1/nodes/dev-local/hardware-assets");
    let reads = 0;
    page.on("request", (r) => { if (api(r)) { reads++; assert.equal(r.method(), "GET"); } });
    page.on("pageerror", (e) => errors.push(e.message));
    const button = (name) => page.getByRole("button", { name, exact: true });
    const panel = page.getByRole("region", { name: "节点硬件资产" });
    const exact = (text) => panel.getByText(text, { exact: true }).first();
    const hidden = (value) => page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
      document.dispatchEvent(new Event("visibilitychange"));
    }, value);
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await button("登录").click();
    await button("dev-local").click();
    assert.equal(reads, 0);
    const [response] = await Promise.all([page.waitForResponse(api), button("硬件资产").click()]);
    assert.equal(response.status(), 200);
    assert.equal(response.headers()["cache-control"], "no-store");
    assert.equal(await button("历史查询").count(), 0);
    await exact("ASSET-PRIVATE-BOARD").waitFor();
    await exact("ASSET-PRIVATE-RAM").waitFor();
    await exact("空插槽").waitFor();
    await exact("8 GiB").waitFor();
    if (process.env.PILOTD_ASSET_SCREENSHOT) {
      await page.screenshot({ path: process.env.PILOTD_ASSET_SCREENSHOT });
    }
    const search = panel.getByLabel("搜索硬件资产");
    await search.fill("43210000");
    await panel.locator("mark").getByText(/43210000/).waitFor();
    await search.fill("private-usb");
    await exact("ASSET-PRIVATE-USB").waitFor();
    await search.fill("02:13:37:99:22:81");
    await exact("enx021337992281").waitFor();
    await search.fill("");
    await button("PCI 23").click();
    await exact("0000:01:00.0").waitFor();
    await page.setViewportSize({ width: 390, height: 844 });
    await button("下一页").click();
    await exact("0000:01:16.0").waitFor();
    await button("升序").click();
    await exact("0000:01:16.0").waitFor();
    await button("网卡 1").click();
    await exact("02:13:37:99:22:81").waitFor();
    await exact("testnic").waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.setViewportSize({ width: 1440, height: 900 });
    await button("固件 3").click();
    await exact("CPU 微码").waitFor();
    assert.equal(reads, 1);
    fs.writeFileSync(process.argv[3] + "/sys/class/dmi/id/board_name", "ChangedBoard");
    await button("刷新硬件资产").click();
    await exact("ChangedBoard").waitFor();
    assert.equal(reads, 2);
    assert.ok(await page.evaluate(() => !JSON.stringify([localStorage, sessionStorage]).includes("ASSET-PRIVATE")));
    await hidden(true);
    await panel.waitFor({ state: "detached" });
    await page.waitForTimeout(1200);
    assert.equal(reads, 2);
    await hidden(false);
    await exact("ASSET-PRIVATE-BOARD").waitFor();
    // Reproduce a new query after revocation and verify no old identifiers remain.
    const data = await response.json();
    await page.route("**/api/v1/nodes/dev-local/hardware-assets", (route) => route.fulfill({ json: {
      ...data, identifiers_allowed: false, memory: [], usb: [], nics: [], pci: [],
      system: { ...data.system, board_serial: "", uuid: "" }, warnings: ["memory:permission"],
    } }));
    await hidden(true);
    await panel.waitFor({ state: "detached" });
    await hidden(false);
    await panel.getByText(/本机未授权/).waitFor();
    await panel.getByText(/内存条读取权限不足/).waitFor();
    assert.ok(!(await panel.innerText()).includes("ASSET-PRIVATE"));
    await button("硬件健康").click();
    const count = reads;
    await page.waitForTimeout(1300);
    assert.equal(reads, count);
    assert.deepEqual(errors, []);
    console.log("Hardware assets browser E2E PASS");
  } finally {
    await browser.close();
  }
}
run().catch((e) => { console.error(e); process.exitCode = 1; });
