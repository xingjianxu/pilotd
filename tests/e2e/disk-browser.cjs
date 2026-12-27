const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ ignoreHTTPSErrors: true });
    page.setDefaultTimeout(15000);
    const errors = [];
    const methods = [];
    const isDisk = (req) => req.url().endsWith("/disks");
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (req) => { if (isDisk(req)) methods.push(req.method()); });
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    assert.equal(methods.length, 0);
    const [response] = await Promise.all([page.waitForResponse(isDisk), click("磁盘")]);
    assert.equal(response.status(), 200);
    const data = await response.json();
    const panel = page.getByRole("region", { name: "节点磁盘" });
    const section = (name) => panel.getByRole("region", { name, exact: true });
    for (const name of ["硬盘与分区", "文件系统", "Btrfs 子卷"]) await section(name).waitFor();
    const search = panel.getByLabel("搜索磁盘");
    if (data.devices.length) {
      const name = "/dev/" + data.devices[0].name;
      await search.fill(name);
      await section("硬盘与分区").getByText(name, { exact: true }).first().waitFor();
    }
    if (data.subvolumes.length) {
      const name = data.subvolumes[0].path;
      await search.fill(name);
      await section("Btrfs 子卷").getByText(name, { exact: true }).first().waitFor();
    }
    await search.fill("");
    await Promise.all([page.waitForResponse(isDisk), click("刷新磁盘")]);
    assert.equal((await page.waitForResponse(isDisk)).status(), 200);
    assert.ok(methods.length >= 3 && methods.every((method) => method === "GET"));

    // Exercise all thresholds without filling the test runner's disks.
    await page.route("**/disks", (route) => route.fulfill({ json: {
      ...data, partial: false, truncated: false, subvolumes: [],
      filesystems: [79, 80, 90].map((used) => ({
        id: String(used), fs_type: "ext4", devices: [], mount_points: ["/test-" + used],
        used_bytes: used, available_bytes: 100 - used, total_bytes: 110,
      })),
    } }));
    await click("刷新磁盘");
    for (const [level, value] of [["normal", 79], ["warning", 80], ["danger", 90]]) {
      await panel.locator(`[data-level="${level}"][aria-valuenow="${value}"]`).waitFor();
    }
    await page.setViewportSize({ width: 390, height: 844 });
    const urgent = section("文件系统").getByRole("listitem").filter({ hasText: "/test-90" });
    await urgent.getByText("/test-90", { exact: true }).waitFor();
    await urgent.locator('[data-level="danger"][aria-valuenow="90"]').waitFor();
    await urgent.getByText(/可用 10 B/).waitFor();
    await page.setViewportSize({ width: 1280, height: 900 });
    const hidden = (value) => page.evaluate((hidden) => {
      Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
      document.dispatchEvent(new Event("visibilitychange"));
    }, value);
    await hidden(true);
    const count = methods.length;
    await page.waitForTimeout(10500);
    assert.equal(methods.length, count);
    await Promise.all([page.waitForResponse(isDisk), hidden(false)]);
    await click("系统服务");
    const after = methods.length;
    await page.waitForTimeout(10500);
    assert.equal(methods.length, after);
    assert.deepEqual(errors, []);
    console.log("Disk browser E2E PASS");
  } finally {
    await browser.close();
  }
}
run().catch((error) => { console.error(error); process.exitCode = 1; });
