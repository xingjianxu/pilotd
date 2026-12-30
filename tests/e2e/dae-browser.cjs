const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

const domain = "probe-private-dae.test";
const sourceIp = "192.0.2.10";
const firstRelay = "First fixture relay";
const outbound = "Test auto outbound";
const daeApi = "/api/v1/nodes/dev-local/dae/";
const daePage = "/nodes/dev-local/dae";

async function exerciseCrossLinks(page, view) {
  // Supply only the existing LAN and domain inputs. The dae view and filtering
  // operate on the isolated Agent's real snapshot API.
  const now = Date.now();
  await page.route(/\/api\/v1\/nodes\/dev-local\/domains(?:\?.*)?$/, (route) => route.fulfill({ json: {
    node_id: "dev-local", module_state: "ok", coverage: "complete", reason: "",
    source_note: "fixture", estimated: true, coverage_by_obs: [],
    domains: [{
      scope: "lan", observation_point: "lan_ingress", direction: "upload", source: "dns",
      domain, evidence: "dns_answer", metering_coverage: "complete", bytes: 1024,
      last_collected_at_ms: now, quality: "ok", is_estimated: true,
    }],
  }}));
  await view("域名流量").click();
  await view(`查看 ${domain} 的 dae 代理连接`).click();
  await page.getByText(domain, { exact: true }).first().waitFor();
  await page.getByText(`域名 ${domain}`, { exact: true }).waitFor();
  assert.equal(await page.getByText(/2001:db8::10/).count(), 0);
  const fromDomain = new URL(page.url());
  assert.equal(fromDomain.pathname, daePage);
  assert.ok(!fromDomain.href.includes(domain));

  const device = {
    ips: [sourceIp], scopes: ["lan"], via: "", scope: "lan", ip: sourceIp,
    mac: "02:00:00:de:ae:01", hostname: "dae-fixture-client", peer: "",
    upload: 1024, download: 2048, up_bps: 128, down_bps: 256, merged: 1, last_ms: now,
  };
  await page.route(/\/api\/v1\/nodes\/dev-local\/lan_clients\/peers\?[^/]*$/, (route) => {
    const detail = new URL(route.request().url()).searchParams.has("mac");
    return route.fulfill({ json: {
      device: detail ? device : null, interfaces: [], rows: detail ? [] : [device],
      total: detail ? 0 : 1, points: [], partial: false, last_ms: now, offline: false,
    } });
  });
  await view("内网设备").click();
  await page.locator(".device-link").filter({ hasText: device.hostname }).click();
  await view("查看 dae 代理连接").click();
  await page.getByText(domain, { exact: true }).first().waitFor();
  await page.getByText(`源 IP ${sourceIp}`, { exact: true }).waitFor();
  const fromDevice = new URL(page.url());
  assert.equal(fromDevice.pathname, daePage);
  assert.ok(!fromDevice.href.includes(sourceIp));
  assert.equal(await page.getByText(/2001:db8::10/).count(), 0);
  await view("清除关联筛选").click();
  await page.getByText(/2001:db8::10/).first().waitFor();
}

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(25000);
    const errors = [];
    const methods = [];
    let reads = 0;
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (request) => {
      const url = new URL(request.url());
      if (url.pathname.startsWith(daeApi)) {
        reads++;
        methods.push(request.method());
      }
    });
    const view = (name) => page.getByRole("button", { name, exact: true });
    await page.goto(process.argv[2]);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await view("登录").click();
    await view("dev-local").click();
    assert.equal(reads, 0);
    await view("dae 透明代理").click();
    if (process.argv[3]) {
      const fs = require("node:fs/promises");
      const mode = process.argv[3] + "/mode";
      await page.getByText(/暂未发现本机 dae/).first().waitFor();
      await fs.writeFile(mode + ".new", "anonymous\n");
      await fs.rename(mode + ".new", mode);
      await page.getByText("v2.1.3", { exact: true }).first().waitFor();
      assert.ok(reads >= 2);
      assert.ok(methods.every((method) => method === "GET"));
      assert.deepEqual(errors, []);
      return;
    }
    await page.getByText("v2.1.3", { exact: true }).first().waitFor();
    assert.equal(new URL(page.url()).pathname, daePage);
    await view("出站组").click();
    await page.getByText(outbound, { exact: true }).first().waitFor();
    await page.getByText(/IPv4 可用 2\/2/).first().waitFor();
    await view("代理节点").click();
    await page.getByText(firstRelay, { exact: true }).first().waitFor();
    const family = page.getByLabel("筛选探测地址族");
    for (const [shown, excluded] of [["4", "6"], ["6", "4"]]) {
      await family.selectOption(shown);
      await page.getByRole("cell", { name: `IPv${shown}`, exact: true }).first().waitFor();
      assert.equal(await page.getByRole("cell", { name: `IPv${excluded}`, exact: true }).count(), 0);
    }
    await family.selectOption("");

    await view("历史").click();
    await page.getByRole("region", { name: "选路切换记录" }).getByText(outbound, { exact: true }).waitFor();
    await page.getByLabel("选择历史代理节点与探测类型").waitFor();
    await page.getByLabel("选择历史出站").waitFor();

    await view("代理连接").click();
    await page.getByText(domain, { exact: true }).first().waitFor();
    assert.ok(await page.getByText(/2001:db8::10/).count() > 0);
    await view("DNS").click();
    await page.getByText(/probe-private-dae\.test/).first().waitFor();
    await view("诊断").click();
    await page.getByText("eth-fixture", { exact: true }).first().waitFor();

    await exerciseCrossLinks(page, view);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByText(domain, { exact: true }).first().waitFor();
    assert.ok(await page.locator("#console-content").evaluate((node) => node.scrollWidth <= node.clientWidth + 1));
    await page.setViewportSize({ width: 1280, height: 900 });

    await view("节点概览").click();
    const stoppedAt = reads;
    await page.waitForTimeout(5600);
    assert.equal(reads, stoppedAt);
    assert.ok(methods.length > 0);
    assert.ok(methods.every((method) => method === "GET"));
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}

run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
