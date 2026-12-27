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
    const checkRanking = async () => {
      await page.getByRole("heading", { name: "域名流量排行（估算）" }).waitFor();
      await page.getByText("dns.test", { exact: true }).first().waitFor();
      await page.getByText("tls.test", { exact: true }).first().waitFor();
      await page.getByRole("row").filter({ hasText: "QUIC" }).filter({ hasText: "未归属" }).first().waitFor();
      assert.doesNotMatch(await page.getByRole("main").innerText(), /30 天历史排行|零分母|\bunknown\b|\bother\b/);
    };
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    await click("域名流量");
    await checkRanking();
    await click("历史查询");
    await click("7天");
    await page.getByRole("heading", { name: "每小时流量与归属覆盖率" }).waitFor();
    await checkRanking();
    await page.getByLabel("筛选观测点").selectOption("wan_egress");
    await page.getByText("归属覆盖率无数据").waitFor();

    // Supply an already combined row without generating thousands of domains.
    await page.route("**/domains?**", route => route.fulfill({ json: {
      module_state: "ok", coverage: "full", estimated: true,
      coverage_by_obs: [{ scope: "test", observation_point: "lan", observed_bytes: 128,
        attributed_bytes: 128, other_bytes: 128, unknown_bytes: 0, attribution_coverage_ratio: 1,
        metering_coverage: "full", estimated: true }],
      domains: [{ domain: "other", evidence: "merged", is_estimated: true, bytes: 128,
        scope: "test", observation_point: "lan", direction: "upload", metering_coverage: "full" }],
    }}));
    await page.getByLabel("筛选观测点").selectOption("lan");
    await click("实时监控");
    await page.getByText("其他域名（合并）").first().waitFor();
    await page.getByText("100.0%", { exact: true }).first().waitFor();
    assert.deepEqual(errors, []);
    console.log("PASS domains browser");
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
