const assert = require("node:assert/strict");
const { matches, responseFor, runBrowser } = require("./browser.cjs");

runBrowser(process.argv[2], async (page, { click, requests }) => {
  const first = await responseFor(page, "agent", () => click("Agent 诊断"));
  assert.ok(first.resource.rss_bytes > 0);
  assert.equal(first.list_scan ?? null, null);
  const panel = page.getByRole("region", { name: "Agent 诊断", exact: true });
  const lookup = (name) => panel.getByRole("button", { name, exact: true });
  const threads = await responseFor(page, "agent", () => lookup("查看线程").click(), (body) => body.threads === true);
  assert.ok(threads.threads.rows.length > 0);
  const table = panel.getByRole("region", { name: "Agent 线程", exact: true });
  await table.waitFor();
  await lookup("关闭线程").click();
  await table.waitFor({ state: "hidden" });

  await click("系统服务");
  const count = requests.length;
  await page.waitForTimeout(1250);
  assert.equal(requests.length, count);
  assert.ok(requests.every((request) => matches(request, "agent")));
  console.log("Agent diagnostics browser E2E PASS");
}).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
