const assert = require("node:assert/strict");
const { responseFor, runBrowser } = require("./browser.cjs");

const [, , url, processName, pid] = process.argv;
runBrowser(url, async (page, { click }) => {
  const first = await responseFor(page, "list", () => click("进程管理"));
  const management = page.getByRole("region", { name: "节点进程管理", exact: true });
  const target = management.getByRole("button", { name: processName, exact: true });
  await target.click();
  const panel = page.getByRole("region", { name: "进程操作", exact: true });
  const prepare = await responseFor(page, "prepare",
    () => panel.getByRole("button", { name: "强制终止", exact: true }).click());
  assert.equal(prepare.pid, Number(pid));
  assert.equal(prepare.signal, "KILL");

  const dialog = page.getByRole("dialog", { name: "确认强制终止进程", exact: true });
  const confirm = dialog.getByRole("button", { name: "确认强制终止", exact: true });
  const input = dialog.getByLabel("输入目标 PID 确认");
  assert.ok(await confirm.isDisabled());
  await input.fill(String(Number(pid) + 1));
  assert.ok(await confirm.isDisabled());
  await input.fill(pid);
  const result = await responseFor(page, "commit", () => confirm.click());
  assert.equal(result.status, "sent");
  // The same pidfd observation must survive both the zombie frame and removal.
  const exited = panel.getByText("已观察到目标退出。", { exact: true });
  await exited.waitFor();
  const row = first.rows.find((candidate) => candidate.pid === Number(pid));
  assert.ok(row);
  let zombie = true;
  await page.route("**/api/v1/nodes/*/processes", async (route) => {
    if (!zombie || route.request().postDataJSON()?.scope !== "list") return route.fallback();
    const response = await route.fetch();
    const data = await response.json();
    data.rows = data.rows.filter((entry) => entry.pid !== row.pid);
    data.rows.push({ ...row, state: "Z" });
    data.sampled_at_ms += 1;
    return route.fulfill({ response, json: data });
  });
  await click("刷新进程");
  await panel.getByText("进程已退出，等待父进程回收。").waitFor();
  assert.ok(await exited.isVisible());
  assert.equal(await panel.getByRole("button").count(), 0);
  zombie = false;
  await target.waitFor({ state: "hidden" });
  await panel.getByText("已观察到目标退出。", { exact: true }).waitFor();
  assert.equal(await panel.getByRole("button").count(), 0);
  console.log("Authorized process operations browser E2E PASS");
}).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
