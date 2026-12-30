const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

const [, , origin, peer, deniedPort, natPort, echoPort, seeded] = process.argv;
const apiPath = "/api/v1/nodes/dev-local/firewall";
const viewPath = "/nodes/dev-local/firewall";

function isFirewall(request) {
  return new URL(request.url()).pathname === apiPath;
}

function assertNoDetailsSubscription() {
  return !window.__PILOTD_APP__?.getSubscription()?.requests.some(
    ({ module_id, include_details }) => module_id === "conntrack" && include_details,
  );
}

function sendPacket(port) {
  execFileSync("nsenter", ["-t", peer, "-n", "--", "python3", "-c", `
import socket, sys
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client:
    client.sendto(b"pilotd-test", ("192.0.2.1", int(sys.argv[1])))
`, port], { timeout: 5000 });
}

async function checkManagement(page, button) {
  await button("规则管理").click();
  await button("添加规则").click();
  const rule = page.getByRole("group", { name: /^规则 \d+$/ }).last();
  await rule.getByLabel("动作").selectOption("drop");
  await rule.getByLabel("协议").selectOption("udp");
  await rule.getByLabel("目标端口").fill("41920");
  const responseFor = (action) => page.waitForResponse((result) => {
    const request = result.request();
    return isFirewall(request) && request.method() === "POST"
      && request.postDataJSON()?.action === action;
  });

  const [preview] = await Promise.all([responseFor("preview"), button("校验并预览").click()]);
  assert.equal(preview.status(), 200);
  assert.ok((await preview.json()).config.rules.some((rule) => rule.port === 41920));
  const dialog = page.getByRole("dialog", { name: "预览防火墙变更" });
  const [applied] = await Promise.all([
    responseFor("apply"),
    dialog.getByRole("button", { name: "试应用", exact: true }).click(),
  ]);
  assert.equal(applied.status(), 200);
  await button("保留变更").click();
  const [confirmed] = await Promise.all([responseFor("confirm"), button("确认保留").click()]);
  assert.equal(confirmed.status(), 200);
  assert.equal((await confirmed.json()).management.pending, null);
}

async function run() {
  assert.equal(process.ppid, 1, "Start this test inside the isolated firewall fixture");
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(12000);
    const errors = [];
    let reads = 0;
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (request) => {
      if (isFirewall(request) && request.method() === "GET") reads++;
    });
    const button = (name) => page.getByRole("button", { name, exact: true });
    await page.goto(origin);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await button("登录").click();
    await button("dev-local").click();
    assert.equal(reads, 0);
    const [snapshot] = await Promise.all([
      page.waitForResponse((response) => isFirewall(response.request())),
      button("防火墙").click(),
    ]);
    assert.equal(snapshot.status(), 200);
    assert.equal(snapshot.headers()["cache-control"], "no-store");
    assert.equal(new URL(page.url()).pathname, viewPath);
    await page.waitForFunction(assertNoDetailsSubscription);
    const main = page.getByRole("main");
    const filter = page.getByLabel("筛选规则集");
    await filter.fill("fixture-drop");
    await main.getByText("fixture-drop", { exact: false }).first().waitFor();
    await main.getByText("fixture-unmetered", { exact: false }).first().waitFor({ state: "hidden" });
    await filter.fill("");

    const refresh = async () => {
      const [result] = await Promise.all([
        page.waitForResponse((response) => isFirewall(response.request()) && response.status() === 200),
        button("刷新").click(),
      ]);
      return result.json();
    };
    sendPacket(deniedPort);
    const counted = await refresh();
    const initial = await snapshot.json();
    assert.equal(counted.ruleset.fingerprint, initial.ruleset.fingerprint);
    const hits = (result) => BigInt(result.ruleset.rules.find((r) => r.comment === "fixture-drop").counter.packets);
    assert.equal(hits(counted), hits(initial) + 1n);
    await button("拦截与趋势").click();
    await page.getByRole("region", { name: "规则计数 · 包/秒" }).locator("canvas").waitFor();
    if (seeded === "true") {
      await main.getByText("192.0.2.2", { exact: true }).first().waitFor();
      await main.getByText(`UDP/${deniedPort}`, { exact: true }).first().waitFor();
    }

    await button("NAT 映射").click();
    await page.waitForFunction(() => window.__PILOTD_APP__?.getSubscription()?.requests.some(
      ({ module_id, include_details }) => module_id === "conntrack" && include_details,
    ));
    sendPacket(natPort);
    await page.waitForFunction(({ natPort, echoPort }) => {
      const entries = window.__PILOTD_APP__?.getFlowState()?.["dev-local"]?.entries;
      return entries?.some((row) => row.dst_port === Number(natPort) && row.nat_dst_port === Number(echoPort));
    }, { natPort, echoPort });
    await main.getByText(new RegExp(`:${natPort}\\b`)).first().waitFor();
    await main.getByText(new RegExp(`:${echoPort}\\b`)).first().waitFor();

    await button("规则集").click();
    await page.waitForFunction(assertNoDetailsSubscription);
    await refresh();
    execFileSync("nft", ["add", "chain", "inet", "fixture_firewall", "browser_change"], { timeout: 5000 });
    const reconfigured = await refresh();
    assert.notEqual(reconfigured.ruleset.fingerprint, counted.ruleset.fingerprint);
    await page.getByText("当前会话尚未观测到变化").waitFor({ state: "hidden" });
    await page.locator(".firewall-changes li").first().waitFor();
    await button("暂停刷新").click();
    const stoppedAt = reads;
    await page.waitForTimeout(10800);
    assert.equal(reads, stoppedAt);
    await button("恢复刷新").click();
    await page.setViewportSize({ width: 390, height: 844 });
    assert.ok(await page.locator("#console-content").evaluate((node) => node.scrollWidth <= node.clientWidth + 1));
    await page.setViewportSize({ width: 1280, height: 900 });
    await checkManagement(page, button);

    await button("节点概览").click();
    const afterExit = reads;
    await page.waitForTimeout(10800);
    assert.equal(reads, afterExit);
    assert.deepEqual(errors, []);
    console.log("PASS browser ruleset, rank display, live NAT subscription, pause/exit, mobile layout and rule confirmation");
  } finally {
    await browser.close();
  }
}

run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
