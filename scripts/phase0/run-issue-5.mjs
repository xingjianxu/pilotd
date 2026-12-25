import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { spawn } from "node:child_process";

const DIST_DIR = process.env.BUILD_OUT_DIR || "/data/pilotd/dev/tmp/5/build/web";
const REPORT_DIR = process.env.REPORT_DIR || "/data/pilotd/dev/tmp/5/reports";
const CHROME =
  process.env.CHROME_BIN ||
  "/home/xingjian/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome";

fs.mkdirSync(REPORT_DIR, { recursive: true });

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
};

function startServer() {
  return new Promise((resolve) => {
    const srv = http.createServer((req, res) => {
      const urlPath = (req.url || "/").split("?")[0];
      let filePath = path.join(DIST_DIR, urlPath === "/" ? "index.html" : urlPath);
      if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
        filePath = path.join(DIST_DIR, "index.html");
      }
      const ext = path.extname(filePath);
      res.writeHead(200, { "Content-Type": MIME[ext] || "application/octet-stream" });
      fs.createReadStream(filePath).pipe(res);
    });
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      resolve({ srv, url: `http://127.0.0.1:${addr.port}` });
    });
  });
}

function pct(sorted, p) {
  if (!sorted.length) return 0;
  return Number(sorted[Math.min(sorted.length - 1, Math.round((sorted.length - 1) * p))].toFixed(2));
}

async function waitForJson(url, timeoutMs = 10000) {
  const end = Date.now() + timeoutMs;
  while (Date.now() < end) {
    try {
      const r = await fetch(url);
      if (r.ok) return await r.json();
    } catch {}
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`timeout waiting for ${url}`);
}

class CDP {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.id = 0;
    this.pending = new Map();
    this.ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(JSON.stringify(msg.error)));
        else resolve(msg.result);
      }
    });
  }
  async open() {
    if (this.ws.readyState === WebSocket.OPEN) return;
    await new Promise((res, rej) => {
      this.ws.addEventListener("open", res, { once: true });
      this.ws.addEventListener("error", rej, { once: true });
    });
  }
  send(method, params = {}) {
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async eval(expression) {
    const res = await this.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (res.exceptionDetails) {
      throw new Error(`eval error: ${JSON.stringify(res.exceptionDetails)}`);
    }
    return res.result?.value;
  }
  close() {
    this.ws.close();
  }
}

async function run() {
  const { srv, url } = await startServer();
  const cdpPort = 9333 + Math.floor(Math.random() * 500);
  const userDataDir = path.join(REPORT_DIR, "chrome-profile");
  fs.rmSync(userDataDir, { recursive: true, force: true });

  const chrome = spawn(
    CHROME,
    [
      "--headless=new",
      "--no-sandbox",
      "--disable-gpu-sandbox",
      "--disable-dev-shm-usage",
      "--enable-precise-memory-info",
      "--window-size=1440,900",
      `--user-data-dir=${userDataDir}`,
      `--remote-debugging-port=${cdpPort}`,
      url,
    ],
    { stdio: "ignore" },
  );

  let cdp;
  try {
    const targets = await waitForJson(`http://127.0.0.1:${cdpPort}/json/list`);
    const page = targets.find((t) => t.type === "page") || targets[0];
    cdp = new CDP(page.webSocketDebuggerUrl);
    await cdp.open();
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });

    // Wait for React + __PILOTD_BENCH__
    for (let i = 0; i < 60; i++) {
      const ok = await cdp.eval("Boolean(window.__PILOTD_BENCH__)");
      if (ok) break;
      await new Promise((r) => setTimeout(r, 150));
    }
    const ver = await cdp.eval("navigator.userAgent");

    // Helper: measure 15 snapshot replacements in a given table mode
    async function benchMode(mode, startSeq) {
      await cdp.eval(`window.__PILOTD_BENCH__.setTableMode(${JSON.stringify(mode)})`);
      await cdp.eval("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))");
      const raw = await cdp.eval(`(async () => {
        const frames = [];
        const filterMs = [];
        for (let i = 0; i < 15; i++) {
          const t0 = performance.now();
          window.__PILOTD_BENCH__.pushSnapshot(${startSeq} + i);
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          frames.push(performance.now() - t0);
        }
        const f0 = performance.now();
        window.__PILOTD_BENCH__.setFilter("192.168.10.1");
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        filterMs.push(performance.now() - f0);
        window.__PILOTD_BENCH__.setFilter("");
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        const st = window.__PILOTD_BENCH__.getState();
        const mem = performance.memory ? performance.memory.usedJSHeapSize : 0;
        return { frames, filterMs: filterMs[0], state: st, jsHeapBytes: mem };
      })()`);
      raw.frames.sort((a, b) => a - b);
      return {
        mode,
        replacements: 15,
        frame_ms_p50: pct(raw.frames, 0.5),
        frame_ms_p95: pct(raw.frames, 0.95),
        frame_ms_max: pct(raw.frames, 1.0),
        filter_interaction_ms: Number(raw.filterMs.toFixed(2)),
        dom_nodes: raw.state.domNodes,
        row_count: raw.state.rowCount,
        js_heap_mib: Number((raw.jsHeapBytes / 1048576).toFixed(2)),
      };
    }

    const modeVirtual = await benchMode("virtual", 10);
    const modePaged500 = await benchMode("paged-500", 40);
    const modeFull2000 = await benchMode("full-2000", 70);

    // Scenario 2: Pause, push 15 new snapshots, filter frozen, tick charts, resume
    await cdp.eval(`window.__PILOTD_BENCH__.setTableMode("virtual")`);
    await cdp.eval("window.__PILOTD_BENCH__.pushSnapshot(100)");
    await cdp.eval("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))");
    const pauseCheck = await cdp.eval(`(async () => {
      window.__PILOTD_BENCH__.setPaused(true);
      await new Promise(r => requestAnimationFrame(r));
      for (let s = 101; s <= 115; s++) {
        window.__PILOTD_BENCH__.pushSnapshot(s);
      }
      const chartTickMs = window.__PILOTD_BENCH__.tickCharts();
      window.__PILOTD_BENCH__.setFilter("UDP");
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const whilePaused = window.__PILOTD_BENCH__.getState();
      window.__PILOTD_BENCH__.setFilter("");
      window.__PILOTD_BENCH__.setPaused(false);
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const afterResume = window.__PILOTD_BENCH__.getState();
      return { chartTickMs, whilePaused, afterResume };
    })()`);

    // Scenario 3: 1 Hz chart updates, theme light->dark, resize, 1-year 8760-pt view
    const chartBench = await cdp.eval(`(async () => {
      const tickMs = [];
      for (let i = 0; i < 10; i++) {
        tickMs.push(window.__PILOTD_BENCH__.tickCharts());
      }
      const lightState = window.__PILOTD_BENCH__.getState();
      const tTheme0 = performance.now();
      window.__PILOTD_BENCH__.setTheme("dark");
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const themeSwitchMs = performance.now() - tTheme0;
      const darkState = window.__PILOTD_BENCH__.getState();

      const tResize0 = performance.now();
      window.__PILOTD_BENCH__.setContainerWidth(760);
      const waitWidth = async (pred, timeoutMs = 1500) => {
        const end = performance.now() + timeoutMs;
        while (performance.now() < end) {
          await new Promise(r => requestAnimationFrame(r));
          const w = document.querySelector(".chart-host canvas")?.width || 0;
          if (pred(w)) return w;
        }
        return document.querySelector(".chart-host canvas")?.width || 0;
      };
      const canvasNarrow = await waitWidth((w) => w > 0 && w < 500);
      const resizeMs = performance.now() - tResize0;
      const tRestore0 = performance.now();
      window.__PILOTD_BENCH__.setContainerWidth(null);
      const canvasWide = await waitWidth((w) => w > 600);
      const resizeRestoreMs = performance.now() - tRestore0;

      const tHist0 = performance.now();
      window.__PILOTD_BENCH__.setRangeMode("history-1y");
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const histRenderMs = performance.now() - tHist0;

      return {
        tickMs,
        lightTokens: lightState.resolvedTokens,
        darkTokens: darkState.resolvedTokens,
        themeSwitchMs: Number(themeSwitchMs.toFixed(2)),
        resizeMs: Number(resizeMs.toFixed(2)),
        resizeRestoreMs: Number(resizeRestoreMs.toFixed(2)),
        canvasNarrow,
        canvasWide,
        histRenderMs: Number(histRenderMs.toFixed(2)),
      };
    })()`);
    chartBench.tickMs.sort((a, b) => a - b);

    // Linked cursor check via real CDP mouseMoved over the first chart overlay
    const overlayRect = await cdp.eval(`(() => {
      const el = document.querySelectorAll(".chart-host .u-over")[0];
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width * 0.5, y: r.top + r.height * 0.5 };
    })()`);
    let linkedCursor = { dispatched: false, net_readout: "", cpu_readout: "", synced: false };
    if (overlayRect) {
      await cdp.send("Input.dispatchMouseEvent", {
        type: "mouseMoved",
        x: Math.round(overlayRect.x),
        y: Math.round(overlayRect.y),
      });
      await cdp.eval("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))");
      const readouts = await cdp.eval(`Array.from(document.querySelectorAll(".cursor-bar")).map(el => el.textContent || "")`);
      linkedCursor = {
        dispatched: true,
        net_readout: readouts[0] || "",
        cpu_readout: readouts[1] || "",
        synced: Boolean(readouts[0]?.startsWith("t=") && readouts[1]?.startsWith("t=")),
      };
    }

    // Save screenshots (dark + light)
    const darkShot = await cdp.send("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(path.join(REPORT_DIR, "issue-5-dark.png"), Buffer.from(darkShot.data, "base64"));
    await cdp.eval(`window.__PILOTD_BENCH__.setTheme("light"); window.__PILOTD_BENCH__.setRangeMode("live-1hz");`);
    await cdp.eval("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))");
    const lightShot = await cdp.send("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(path.join(REPORT_DIR, "issue-5-light.png"), Buffer.from(lightShot.data, "base64"));

    // Collect dist chunk summary
    const assetsDir = path.join(DIST_DIR, "assets");
    const allChunks = fs.readdirSync(assetsDir).map((f) => ({
      file: f,
      bytes: fs.statSync(path.join(assetsDir, f)).size,
    }));
    const totalBytes = allChunks.reduce((a, b) => a + b.bytes, 0);
    const coreChunks = allChunks.filter((c) => c.file.startsWith("index-") || c.file.startsWith("uplot-"));
    const lazyBytes = totalBytes - coreChunks.reduce((a, b) => a + b.bytes, 0);

    const out = {
      browser: ver,
      table_modes: {
        virtual_2000: modeVirtual,
        paged_500: modePaged500,
        full_2000: modeFull2000,
      },
      pause_filter_resume: {
        chart_tick_ms_while_paused: Number(pauseCheck.chartTickMs.toFixed(2)),
        while_paused_rendered_seq: pauseCheck.whilePaused.renderedSeq,
        while_paused_latest_incoming: pauseCheck.whilePaused.latestIncomingSeq,
        while_paused_filtered_rows: pauseCheck.whilePaused.rowCount,
        dropped_stale_count: pauseCheck.whilePaused.droppedStaleCount,
        after_resume_rendered_seq: pauseCheck.afterResume.renderedSeq,
        after_resume_row_count: pauseCheck.afterResume.rowCount,
      },
      charts_and_theme: {
        uplot_setdata_2charts_ms_p50: pct(chartBench.tickMs, 0.5),
        uplot_setdata_2charts_ms_max: pct(chartBench.tickMs, 1.0),
        light_tokens: chartBench.lightTokens,
        dark_tokens: chartBench.darkTokens,
        theme_switch_ms: chartBench.themeSwitchMs,
        resize_ms: chartBench.resizeMs,
        resize_restore_ms: chartBench.resizeRestoreMs,
        canvas_width_narrow: chartBench.canvasNarrow,
        canvas_width_wide: chartBench.canvasWide,
        history_1y_8760pts_render_ms: chartBench.histRenderMs,
        linked_cursor: linkedCursor,
      },
      bundle_summary: {
        total_asset_files: allChunks.length,
        total_assets_bytes: totalBytes,
        core_chunks: coreChunks,
        other_lazy_chunks_count: allChunks.length - coreChunks.length,
        other_lazy_chunks_bytes: lazyBytes,
      },
    };
    fs.writeFileSync(path.join(REPORT_DIR, "issue-5-results.json"), JSON.stringify(out, null, 2));
    console.log(JSON.stringify(out, null, 2));
  } finally {
    if (cdp) cdp.close();
    chrome.kill("SIGTERM");
    srv.close();
    fs.rmSync(userDataDir, { recursive: true, force: true });
  }
}

run().catch((e) => {
  console.error(e);
  process.exit(1);
});
