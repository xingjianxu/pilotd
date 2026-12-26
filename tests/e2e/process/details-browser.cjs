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
  console.log("Process details browser E2E PASS");
}).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
