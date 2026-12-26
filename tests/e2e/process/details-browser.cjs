const assert = require("node:assert/strict");
const { responseFor, runBrowser } = require("./browser.cjs");

const [, , url, workerName, parentName] = process.argv;
runBrowser(url, async (page, { click }) => {
  await responseFor(page, "list", () => click("进程管理"));
  const management = page.getByRole("region", { name: "节点进程管理" });
  await management.getByRole("button", { name: workerName, exact: true }).click();
  await management.getByRole("button", { name: "深入查看", exact: true }).click();
  const panel = page.getByRole("region", { name: "深入查看进程", exact: true });
  const lookup = (name) => panel.getByRole("button", { name, exact: true });
  const threads = await responseFor(page, "threads", () => lookup("线程").click());
  assert.ok(threads.data.threads.length >= 2);
  await panel.getByRole("table", { name: "进程线程", exact: true }).waitFor();

  await lookup("内存精查").click();
  const { data: memory } = await responseFor(page, "memory", () => lookup("读取 PSS 与内存页").click());
  assert.ok(memory.rss_bytes >= memory.pss_bytes && memory.pss_bytes > 0);

  await lookup("文件描述符").click();
  const { data: fds } = await responseFor(page, "fds", () => lookup("统计文件描述符").click());
  assert.ok(fds.count >= 8 && fds.sockets >= 2 && fds.pipes >= 2 && fds.files_or_devices >= 1);
  await lookup("加入对比 0/3").click();
  await management.getByRole("button", { name: parentName, exact: true }).click();
  await lookup("加入对比 1/3").click();
  await responseFor(page, "detail", () => lookup("进程对比").click());
  assert.equal(await panel.getByRole("button", { name: "移除", exact: true }).count(), 2);
  await panel.getByText(/^CPU .*RSS /).first().waitFor();

  await click("系统服务");
  // Only the service and journal responses below are fixtures. Process reads
  // still go through the actual Hub and Agent before adding service ownership.
  const unit = "pilotd-test-fixture.service";
  const other = "other-pilotd-test-fixture.service";
  let logAllowed = false;
  const logQueries = [];
  await page.route("**/api/v1/nodes/*/processes", async (route) => {
    if (route.request().postDataJSON()?.scope !== "detail") return route.fallback();
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    return route.fulfill({ response, json: { ...(await response.json()), unit, can_view_logs: true } });
  });
  await page.route("**/api/v1/nodes/*/systemd/services", (route) => {
    const service = (name, can_log) => ({
      name, can_log, description: "isolated service fixture", active_state: "active",
      sub_state: "running", unit_file_state: "enabled", can_control: false,
    });
    return route.fulfill({ json: { services: [service(unit, logAllowed), service(other, true)] } });
  });
  await page.route("**/api/v1/nodes/*/systemd/logs?*", (route) => {
    const requested = new URL(route.request().url()).searchParams.get("unit");
    logQueries.push(requested);
    assert.equal(requested, unit);
    return route.fulfill({ json: { entries: [{
      cursor: "sample", timestamp_ms: Date.now(), priority: 5, message: "日志精确匹配",
      category: "", source: unit,
    }], has_more: false, scan_cursor: "", newest_cursor: "sample" } });
  });
  async function goToJournalFromProcess() {
    await responseFor(page, "list", () => click("进程管理"));
    await management.getByRole("button", { name: parentName, exact: true }).click();
    await management.getByRole("button", { name: "深入查看", exact: true }).click();
    await panel.getByRole("button", { name: "查看服务日志", exact: true }).click();
    assert.equal(new URL(page.url()).pathname, "/nodes/dev-local/systemd");
  }
  const services = page.getByRole("region", { name: "节点系统服务" });
  await goToJournalFromProcess();
  await services.getByText("无法打开该服务的日志", { exact: false }).waitFor();
  assert.deepEqual(logQueries, []);
  assert.equal(await services.getByText(other, { exact: true }).count(), 0);
  logAllowed = true;
  await goToJournalFromProcess();
  await page.getByText("日志精确匹配", { exact: true }).waitFor();
  assert.deepEqual(logQueries, [unit]);
  console.log("Exact service navigation and fresh journal authorization passed with service fixtures");
  console.log("Process details browser E2E PASS");
}).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
