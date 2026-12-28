const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    page.setDefaultTimeout(20000);
    const errors = [];
    const writes = [];
    page.on("pageerror", (e) => errors.push(e.message));
    page.on("request", (r) => {
      if (r.url().includes("/packages") && r.method() === "POST") {
        writes.push(new URL(r.url()).pathname.split("/").pop());
      }
    });
    const button = (name) => page.getByRole("button", { name, exact: true });
    const tree = page.getByText("tree", { exact: true }).first();
    const search = async () => {
      await page.getByLabel("软件包名称或描述").fill("tree");
      await button("搜索").click();
      await tree.waitFor();
    };
    await page.goto(process.env.PILOTD_PACKAGES_TEST_URL);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await button("登录").click();
    await button(process.env.PILOTD_PACKAGES_TEST_NODE).click();
    await button("软件包管理").click();
    await button("详情").first().waitFor();
    await button("搜索软件包").click();
    await page.getByLabel("软件包来源").selectOption("extra");
    await search();
    await button("已安装").first().click();
    await search();
    await page.getByRole("row").filter({ has: tree }).getByRole("button", { name: "卸载" }).click();
    await button("预览卸载清单").click();
    await button("确认执行").waitFor();
    const current = page.locator(".pkg-task").first();
    assert.match(await current.innerText(), /卸载 tree/);
    await button("取消任务").click();
    await current.getByText("已取消", { exact: true }).first().waitFor();
    await button("已安装").click();
    await search();
    await page.setViewportSize({ width: 390, height: 810 });
    await page.locator(".pkg-panel .compact-list").getByText("tree", { exact: true }).first().waitFor();
    assert(await page.evaluate(() => document.body.scrollWidth <= innerWidth));
    assert.deepEqual(writes, ["prepare", "cancel"]);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}
run().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
