// Exercise management writes only against the isolated monitors fixture.
const assert = require("node:assert/strict");
const { randomUUID } = require("node:crypto");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function testConfig(page, origin, secondId, csrf, suffix) {
  const main = page.getByRole("main");
  const button = (name) => main.getByRole("button", { name, exact: true });
  const picker = main.getByRole("group", { name: "配置节点" });
  const select = (id) => picker.getByRole("button", { name: id, exact: true }).click();
  const sys = main.getByLabel("sys interval_ms", { exact: true });
  const net = main.getByLabel("net_if interval_ms", { exact: true });
  const refresh = async () => {
    const result = page.waitForResponse((res) => new URL(res.url()).pathname === "/api/v1/nodes/configs");
    await button("刷新").click();
    assert.equal((await result).status(), 200);
  };

  await picker.getByRole("button", { name: secondId, exact: true }).waitFor();
  await select("dev-local");
  const original = await sys.inputValue();
  const edited = String(Number(original) + 10_000);
  const netEdited = String(Number(await net.inputValue()) + 5_000);
  await sys.fill(edited);
  await net.fill(netEdited);
  await main.getByText("2 个模块有未下发修改", { exact: true }).waitFor();
  assert.equal(await main.locator("[data-dirty=true]").count(), 2);

  await select(secondId);
  assert.notEqual(await sys.inputValue(), edited);
  const secondEdited = String(Number(await sys.inputValue()) + 1_000);
  await sys.fill(secondEdited);
  await select("dev-local");
  assert.equal(await sys.inputValue(), edited);
  assert.equal(await net.inputValue(), netEdited);
  await refresh();
  assert.equal(await sys.inputValue(), edited);
  assert.equal(await net.inputValue(), netEdited);

  // Check a different page and browser navigation without leaving this tab.
  await page.getByRole("button", { name: "节点 Token", exact: true }).click();
  await main.getByRole("heading", { level: 1, name: "节点 Token" }).waitFor();
  await page.goBack();
  await select("dev-local");
  assert.equal(await sys.inputValue(), edited);
  assert.equal(await net.inputValue(), netEdited);
  assert.equal(await page.evaluate(() => window.dispatchEvent(new Event("beforeunload", { cancelable: true }))), false);

  await button("放弃草稿").click();
  const dialog = page.getByRole("dialog", { name: "放弃节点草稿" });
  await dialog.getByRole("button", { name: "继续编辑" }).click();
  assert.equal(await sys.inputValue(), edited);
  await button("放弃草稿").click();
  await dialog.getByRole("button", { name: "确认放弃" }).click();
  assert.equal(await sys.inputValue(), original);
  await select(secondId);
  assert.equal(await sys.inputValue(), secondEdited);
  await button("放弃草稿").click();
  await dialog.getByRole("button", { name: "确认放弃" }).click();

  await page.waitForFunction(() => window.dispatchEvent(new Event("beforeunload", { cancelable: true })));

  // Create an offline test configuration so the writes cannot alter the
  // sampling rate or local parameters of either Agent used by other tests.
  const offline = "admin-browser-config-" + suffix;
  const configUrl = origin + "/api/v1/nodes/" + offline + "/config";
  const seeded = {
    enabled: true,
    interval_ms: 30_000,
    realtime_interval_ms: 1_000,
    topology_every_n: 10,
    details_allowed: false,
    probe_targets: [],
  };
  const overrides = [
    { ...seeded, module_id: "sys" },
    { ...seeded, module_id: "net_if", topology_every_n: 7 },
  ];
  const setConfig = (modules) => page.request.put(configUrl, {
    headers: { "X-CSRF-Token": csrf },
    data: { modules },
  });
  assert.equal((await setConfig(overrides)).status(), 200);
  await refresh();
  await select(offline);
  await sys.fill("50");
  assert.equal(await button("下发采集配置").isDisabled(), true);
  await sys.fill("45000");
  assert.equal(await button("下发采集配置").isEnabled(), true);

  // Refresh a competing change to an untouched field while preserving the draft.
  overrides[0].realtime_interval_ms = 2000;
  assert.equal((await setConfig(overrides)).status(), 200);
  await refresh();
  assert.equal(await sys.inputValue(), "45000");
  assert.equal(await main.getByLabel("sys realtime_interval_ms").inputValue(), "2000");
  // Hold the PUT across navigation. Returning must not allow a second,
  // conflicting write or let a stale read replace the submitted draft.
  let resume;
  const hold = new Promise(resolve => { resume = resolve; });
  await page.route(configUrl, async route => {
    if (route.request().method() === "PUT") await hold;
    await route.continue();
  });
  const saving = page.waitForRequest(req => req.url() === configUrl && req.method() === "PUT");
  const saved = page.waitForResponse(res => res.url() === configUrl && res.request().method() === "PUT");
  await button("下发采集配置").click();
  await saving;
  await page.getByRole("button", { name: "节点 Token", exact: true }).click();
  await main.getByRole("heading", { level: 1, name: "节点 Token" }).waitFor();
  await page.goBack();
  assert.equal(await sys.inputValue(), "45000");
  assert.equal(await sys.isDisabled(), true);
  // An old history entry may refer to a node the Hub no longer knows.
  await page.evaluate(() => {
    history.pushState(null, "", "/nodes/missing-node/metrics");
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  await main.getByRole("heading", { level: 1, name: "多节点对比总览" }).waitFor();
  await page.goBack();
  assert.equal(await sys.inputValue(), "45000");
  assert.equal(await sys.isDisabled(), true);
  assert.equal(await button("下发采集配置").isDisabled(), true);
  resume();
  assert.equal((await saved).status(), 200);
  await page.unroute(configUrl);
  await main.getByText("Hub 已保存期望配置", { exact: true }).waitFor();
  const readback = await (await page.request.get(configUrl)).json();
  assert.deepEqual(readback.desired_modules, [
    { ...overrides[0], interval_ms: 45_000 },
    overrides[1],
  ]);
  assert.equal(await button("下发采集配置").isDisabled(), true);

  await page.setViewportSize({ width: 390, height: 840 });
  const row = main.getByRole("listitem").filter({ has: page.getByLabel("sys interval_ms", { exact: true }) });
  await row.getByText("当前实际生效值", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await row.getByRole("textbox").count(), 3);
  assert.ok(await row.evaluate((el) => el.scrollWidth <= el.clientWidth + 1));
  await main.getByText("SQLite 表、索引与节点容量", { exact: true }).click();
  await main.getByRole("heading", { name: "表与索引" }).waitFor();
  assert.ok(await main.evaluate((el) => el.scrollWidth <= el.clientWidth + 1));
}

async function testTokens(page, origin, suffix) {
  await page.goto(origin + "/tokens");
  const main = page.getByRole("main");
  const button = (name) => main.getByRole("button", { name, exact: true });
  const list = main.getByRole("list", { name: "节点凭据列表" });
  const node = main.getByLabel("节点 ID", { exact: true });
  const ttl = main.getByLabel("有效期秒数", { exact: true });
  const issue = button("签发 Token");
  const plaintext = main.getByTestId("issued-token-plaintext");
  const permanent = "admin-browser-permanent-" + suffix;
  const temporary = "admin-browser-expiring-" + suffix;
  const expireRow = () => list.getByRole("listitem").filter({ hasText: temporary });
  const mutations = [];
  const mutation = (request) => request.method() === "POST" &&
    /^\/api\/v1\/tokens(?:\/|$)/.test(new URL(request.url()).pathname);
  page.on("request", (request) => {
    if (mutation(request)) mutations.push(request.postDataJSON());
  });

  await node.fill(permanent);
  for (const invalid of ["", "abc", "-1", "0", "1.5", "1e2", "9007199254740991"]) {
    await ttl.fill(invalid);
    await issue.click();
    assert.equal(await ttl.getAttribute("aria-invalid"), "true");
    assert.ok(await main.locator("#token-ttl-error").isVisible());
    assert.equal(mutations.length, 0);
  }

  const checkbox = main.getByRole("checkbox", { name: "永不过期" });
  await checkbox.click();
  assert.equal(await ttl.isDisabled(), true);
  await issue.click();
  await plaintext.waitFor();
  assert.equal(mutations.length, 1);
  assert.equal(mutations[0].ttl_secs, null);
  await button("复制 Token").click();
  await main.getByText("已复制 Token", { exact: true }).waitFor();
  await button("隐藏明文").click();
  await plaintext.waitFor({ state: "detached" });
  const permanentRow = list.getByRole("listitem").filter({ hasText: permanent });
  await permanentRow.getByText("有效", { exact: true }).waitFor();
  assert.ok(await permanentRow.getByText("永不过期", { exact: true }).isVisible());

  await node.fill(temporary);
  assert.equal(await ttl.isEnabled(), true);
  await ttl.fill("600");
  await issue.click();
  await plaintext.waitFor();
  await button("隐藏明文").click();
  await expireRow().getByText("有效", { exact: true }).waitFor();
  assert.equal(mutations[1].ttl_secs, 600);
  assert.ok(await expireRow().getByText(/^到期/).isVisible());

  const action = async (row, name) => {
    await row.getByRole("button", { name, exact: true }).click();
    const dialog = page.getByRole("dialog", { name: `确认${name} Token` });
    await dialog.waitFor();
    return dialog;
  };

  let dialog = await action(expireRow(), "轮换");
  assert.match(await dialog.innerText(), /最多再有效 5 分钟/);
  await dialog.getByRole("button", { name: "取消", exact: true }).click();
  await dialog.waitFor({ state: "hidden" });
  assert.equal(mutations.length, 2);

  dialog = await action(expireRow(), "轮换");
  await dialog.getByRole("button", { name: "确认轮换", exact: true }).click();
  await plaintext.waitFor();
  await button("隐藏明文").click();
  assert.equal(mutations.length, 3);
  assert.equal(mutations[2].grace_ttl_secs, 300);
  await expireRow().filter({ hasText: "永不过期" }).getByText("有效", { exact: true }).waitFor();

  dialog = await action(permanentRow, "吊销");
  assert.match(await dialog.innerText(), /连接会断开/);
  await dialog.getByRole("button", { name: "取消", exact: true }).click();
  await dialog.waitFor({ state: "hidden" });
  assert.equal(mutations.length, 3);
  assert.ok(await permanentRow.getByText("有效", { exact: true }).isVisible());
  dialog = await action(permanentRow, "吊销");
  await dialog.getByRole("button", { name: "确认吊销", exact: true }).click();
  await permanentRow.getByText("已吊销", { exact: true }).waitFor();
  assert.equal(mutations.length, 4);
  assert.equal(await permanentRow.getByRole("button", { name: "轮换" }).isDisabled(), true);
  assert.ok(await main.evaluate((el) => el.scrollWidth <= el.clientWidth + 1));
  assert.ok(await permanentRow.evaluate((el) => el.scrollWidth <= el.clientWidth + 1));
}

async function run() {
  const [origin, secondId] = process.argv.slice(2);
  assert.ok(origin && secondId, "expected an isolated Hub origin and second Agent ID");
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    page.setDefaultTimeout(10000);
    await page.addInitScript(() => {
      // Verify the browser action without copying a credential to the host clipboard.
      Object.defineProperty(navigator, "clipboard", {
        value: {
          writeText: async (text) => {
            const secret = document.querySelector("[data-testid=issued-token-plaintext]");
            if (!secret || text !== secret.textContent) throw new Error("Unexpected clipboard value");
          },
        },
      });
    });
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto(origin + "/config");
    await page.getByPlaceholder("输入访问密码").fill("1");
    const login = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/v1/auth/login");
    await page.getByRole("button", { name: "登录", exact: true }).click();
    const session = await (await login).json();
    assert.ok(session.csrf_token);
    const suffix = randomUUID().slice(0, 8);
    await testConfig(page, origin, secondId, session.csrf_token, suffix);
    await testTokens(page, origin, suffix);
    assert.deepEqual(errors, []);
    console.log("Management drafts and Token controls PASS");
  } finally {
    await browser.close();
  }
}

run().catch((error) => { console.error(error); process.exitCode = 1; });
