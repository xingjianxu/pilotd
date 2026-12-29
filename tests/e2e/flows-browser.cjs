// Exercise the display and release paths with deterministic Conntrack snapshots.
// Other WebSocket messages still come from the isolated Hub.
const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));

    let consoleSocket, offline = false;
    let topologyReads = 0, subscriptions = 0;
    await page.route("**/api/v1/nodes/dev-local/topology", route => {
      topologyReads++;
      return route.fulfill({ json: { snapshot_seq: 0 } });
    });
    await page.route("**/api/v1/nodes/dev-local/dhcp", route => route.fulfill({ json: {
      leases: [{ ip: "192.0.2.4", hostname: "vpn-host", expires_at_secs: 0 }],
    } }));
    await page.routeWebSocket("**/api/v1/ws", (socket) => {
      consoleSocket = socket;
      const hub = socket.connectToServer();
      socket.onMessage(frame => {
        if (JSON.parse(frame.toString()).type === "subscribe") subscriptions++;
        hub.send(frame);
      });
      hub.onMessage((frame) => {
        const message = JSON.parse(frame.toString());
        if (message.type === "topology") return;
        if (message.type === "flow_snapshot" || message.type === "flow_cleared") return;
        // The synthetic collector snapshots model a granted lease. Keep the
        // fixture's real Agent policy from masking the collector result.
        const otherLeases = (leases) => (leases ?? []).filter(({ module_id }) => module_id !== "conntrack");
        if (message.type === "lease_status") {
          message.leases = otherLeases(message.leases);
        } else if (message.type === "snapshot") {
          for (const node of message.snapshot.nodes) {
            node.active_leases = otherLeases(node.active_leases);
            if (offline) node.online = false;
          }
        } else if (message.type === "delta") {
          message.node.active_leases = otherLeases(message.node.active_leases);
          if (offline) message.node.online = false;
        }
        socket.send(JSON.stringify(message));
      });
    });
    await page.route("**/api/v1/network/names?**", (route) => route.fulfill({ json: {} }));

    const nodeId = "dev-local";
    const url = process.argv[2];
    const main = page.getByRole("main");
    const button = (name) => page.getByRole("button", { name, exact: true });
    await page.goto(url + "/nodes/dev-local/flows");
    await page.getByLabel("访问密码", { exact: true }).fill("1");
    await button("登录").click();
    await main.getByRole("heading", { level: 1, name: "实时连接明细", exact: true }).waitFor();
    await page.waitForFunction(() => window.__PILOTD_APP__?.getWsState() === "connected");

    let snapshotId = 0;
    const snapshot = (fields) => consoleSocket.send(JSON.stringify({
      type: "flow_snapshot",
      snapshot: {
        node_id: nodeId,
        snapshot_id: ++snapshotId,
        collected_at_ms: Date.now(),
        aggregation_coverage: "full",
        filter_scope: "",
        display_truncated: false,
        scan_incomplete: false,
        total_scanned: 0,
        entries: [],
        tcp_state_counts: [],
        client_active_flows: [],
        ...fields,
      },
    }));

    const denialCode = "ctnetlink:permission_denied";
    snapshot({
      aggregation_coverage: "unavailable",
      filter_scope: denialCode,
      scan_incomplete: true,
    });
    await main.getByText(/权限不足/).first().waitFor();
    assert.equal(await main.getByRole("table").count(), 0);
    const diagnostic = main.locator("details").filter({ hasText: denialCode });
    assert.equal(await diagnostic.evaluate((details) => details.open), false);
    await diagnostic.locator("summary").click();
    await diagnostic.getByText(denialCode, { exact: false }).waitFor();

    snapshot({});
    await main.getByText("当前没有活动连接", { exact: true }).waitFor();
    assert.equal(await main.getByText(/权限不足/).count(), 0);

    const flow = {
      src_ip: "192.0.2.53", dst_ip: "198.51.100.94", src_port: 49152, dst_port: 443,
      proto: 6, tcp_state: "ESTABLISHED", nat_src_ip: null, nat_src_port: 0,
      nat_dst_ip: null, nat_dst_port: 0, fwmark: null, ctmark: null,
      packets_orig: 0, packets_reply: 0, bytes_orig: 0, bytes_reply: 0, acct_available: true,
    };
    snapshot({ total_scanned: 1, entries: [flow] });
    const row = main.getByText(flow.src_ip + ":" + flow.src_port, { exact: true });
    await row.waitFor();
    await button("暂停明细").click();
    await button("恢复明细").waitFor();
    await page.waitForFunction(() => {
      const sub = window.__PILOTD_APP__?.getSubscription();
      return sub?.view === "detail" &&
        sub.requests.map((request) => request.module_id).join(",") === "sys,net_if";
    });

    // A second subscriber may keep the Hub lease alive. Release the live
    // snapshot locally even when the Hub never sends flow_cleared.
    await page.waitForFunction((id) => !window.__PILOTD_APP__.getFlowState()[id], nodeId);
    snapshot({ total_scanned: 1, entries: [flow] }); // late frame after pause
    const search = main.getByLabel("筛选连接明细");
    await search.fill("203.0.113.31");
    await main.getByText(/没有匹配的连接/).first().waitFor();
    await row.waitFor({ state: "hidden" });
    await search.fill(flow.src_ip);
    await row.waitFor();

    await button("恢复明细").click();
    await page.waitForFunction(() => window.__PILOTD_APP__.getSubscription()
      .requests.some((request) => request.module_id === "conntrack" && request.include_details));
    await row.waitFor({ state: "hidden" });
    await main.getByText("等待连接明细快照…").waitFor();
    snapshot({ total_scanned: 1, entries: [flow] });
    await row.waitFor();
    await page.evaluate(() => window.__PILOTD_APP__.reconnectWs());
    await page.waitForFunction((id) => window.__PILOTD_APP__.getWsState() === "connected"
      && !window.__PILOTD_APP__.getFlowState()[id], nodeId);
    await main.getByText("等待连接明细快照…").waitFor();
    snapshot({ total_scanned: 1, entries: [flow] });
    await row.waitFor();
    // The compact route filter belongs to the route section only.
    await button("网络与拓扑").click();
    await button("拓扑概览").click();
    await main.getByText("等待网络拓扑快照…").waitFor();
    await page.waitForFunction((id) => !window.__PILOTD_APP__.getFlowState()[id], nodeId);
    await page.setViewportSize({ width: 390, height: 844 });
    const peer = {
      iface: "wg0", public_key_b64: Buffer.alloc(32, 1).toString("base64"),
      endpoint_ip: "2001:db8:1234:5678:1234:5678:1234:5678", endpoint_port: 51820,
      latest_handshake_sec: 0, tx_bytes: 2048, rx_bytes: 1024,
    };
    const topology = (fields = {}) => consoleSocket.send(JSON.stringify({ type: "topology", topology: {
      node_id: nodeId, snapshot_seq: 1234, collected_at_ms: Date.now(), coverage: "full", degraded_reason: "",
      interfaces: [
        { name: "test0", ifindex: 5, mtu: 1500, kind: "veth", operstate: "up", pppoe_uptime_secs: null },
        { name: "wg0", ifindex: 6, mtu: 1420, kind: "wireguard", operstate: "unknown", pppoe_uptime_secs: null },
      ],
      wg_peers: [peer], neighbors: [{ iface: "test0", ip: "192.0.2.3", mac: "00:11:22:33:44:55", state: 2 }],
      routes: [{ dst_ip: "192.0.2.0", prefix_len: 24, gateway_ip: "", out_iface: "test0", metric: 1, table_id: 254 }],
      ...fields,
    } }));
    topology();
    await main.getByText(/快照 #1234/).waitFor();
    await main.getByText("已连接", { exact: true }).waitFor();
    await main.getByRole("link", { name: "路由 1" }).click();
    const routes = main.getByRole("region", { name: /路由表/ });
    const filter = routes.getByLabel("筛选路由");
    await filter.fill("no-match");
    await routes.getByText("没有匹配的路由").waitFor();
    await filter.fill("test0");
    await routes.getByText("192.0.2.0/24").waitFor();
    await main.getByRole("region", { name: /网络接口/ }).getByText("test0").waitFor();
    await main.getByRole("region", { name: /网络接口/ }).getByText("wg0").waitFor();
    await main.getByRole("region", { name: /邻居表/ }).getByText("192.0.2.3").waitFor();
    assert.equal(await main.getByRole("region", { name: /WireGuard/ }).count(), 0);
    assert.equal(await main.getByRole("link", { name: /WireGuard/ }).count(), 0);

    const previousSubscriptions = subscriptions;
    await button("打开导航").click();
    await button("WireGuard").click();
    const peers = main.getByRole("region", { name: /WireGuard 对端/ });
    await peers.getByText(`[${peer.endpoint_ip}]:51820`).waitFor();
    await peers.getByText("从未").waitFor();
    await peers.getByText("2 KiB / 1 KiB").waitFor();
    await peers.getByText("详情").click();
    await peers.getByText(peer.public_key_b64).waitFor();
    assert.ok(await main.evaluate(el => el.scrollWidth <= el.clientWidth));
    assert.equal(await routes.count(), 0);
    assert.equal(await main.getByLabel("拓扑分区").count(), 0);
    assert.equal(topologyReads, 1);
    assert.equal(subscriptions, previousSubscriptions);
    assert.deepEqual(await page.evaluate(() => window.__PILOTD_APP__.getSubscription().requests), []);
    await page.setViewportSize({ width: 1280, height: 900 });
    const handshake = 1700000000;
    topology({ wg_peers: [{ ...peer, endpoint_ip: "192.0.2.4", latest_handshake_sec: handshake }] });
    await peers.getByRole("table").getByText("vpn-host").waitFor();
    await peers.getByText(await page.evaluate(t => new Date(t * 1000).toLocaleString(), handshake)).waitFor();
    topology({ node_id: "another-node", wg_peers: [] });
    await page.waitForFunction(() => window.__PILOTD_APP__.getTopologyState()["another-node"]);
    await peers.getByText(peer.public_key_b64).waitFor();
    topology({ wg_peers: [] });
    await peers.getByText("暂无记录").waitFor();
    assert.equal(await peers.getByRole("table").count(), 0);
    topology({ wg_peers: [], coverage: "partial", degraded_reason: "wireguard: permission denied" });
    await main.getByText(/拓扑采集不完整/).waitFor();
    await main.getByText("采集诊断").click();
    await main.getByText("wireguard: permission denied").waitFor();
    topology();
    await peers.getByText(peer.public_key_b64).waitFor();
    assert.equal(await main.getByText("采集诊断").count(), 0);
    // Keep the next real Hub updates offline until the cached peer is checked.
    offline = true;
    await main.getByText(/离线快照 #1234/).waitFor();
    await peers.getByText(peer.public_key_b64).waitFor();
    assert.deepEqual(errors, []);
    console.log("Conntrack permission, frozen filtering and topology navigation PASS");
  } finally {
    await browser.close();
  }
}

run().catch((error) => { console.error(error); process.exitCode = 1; });
