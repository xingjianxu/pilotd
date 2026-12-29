import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";

const outDir = process.env.PILOTD_WEB_DIST || "/data/pilotd/dev/tmp/main/build/web";
const COMPRESSIBLE_EXTS = new Set([".html", ".js", ".mjs", ".css", ".svg", ".json"]);

function walkFiles(dir: string): string[] {
  const out: string[] = [];
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...walkFiles(full));
    } else if (entry.isFile()) {
      out.push(full);
    }
  }
  return out;
}

function precompressPlugin(targetDir: string): Plugin {
  return {
    name: "pilotd-precompress",
    apply: "build",
    closeBundle() {
      for (const file of walkFiles(targetDir)) {
        const ext = path.extname(file).toLowerCase();
        if (!COMPRESSIBLE_EXTS.has(ext)) continue;
        const raw = fs.readFileSync(file);
        const br = zlib.brotliCompressSync(raw, {
          params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 9 },
        });
        const gz = zlib.gzipSync(raw, { level: 9 });
        fs.writeFileSync(`${file}.br`, br);
        fs.writeFileSync(`${file}.gz`, gz);
      }
    },
  };
}

// @bixlab/mtone re-exports a CodeBlock component referencing @shikijs/* grammars (~13 MB).
// pilotd does not use CodeBlock, so collapse unused @shikijs/* imports into a single tiny stub.
function stripUnusedShikiPlugin(): Plugin {
  const VIRTUAL_ID = "\0pilotd-empty-shiki";
  return {
    name: "pilotd-strip-unused-shiki",
    enforce: "pre",
    resolveId(id) {
      if (id.startsWith("@shikijs/")) {
        return VIRTUAL_ID;
      }
      return null;
    },
    load(id) {
      if (id === VIRTUAL_ID) {
        return "export default {}; export const bundledLanguages = {}; export const bundledThemes = {}; export function createHighlighterCore() { return Promise.resolve({ codeToHtml: () => '' }); } export function createJavaScriptRegexEngine() { return {}; }";
      }
      return null;
    },
  };
}

export default defineConfig({
  // In xterm 6.0.0 Rollup drops a local enum binding from the ESM
  // requestMode handler. Zellij probes that handler on every attach.
  resolve: {
    alias: [{ find: /^@xterm\/xterm$/, replacement: "@xterm/xterm/lib/xterm.js" }],
  },
  plugins: [stripUnusedShikiPlugin(), react(), precompressPlugin(outDir)],
  build: {
    outDir,
    emptyOutDir: true,
    sourcemap: false,
    rollupOptions: {
      output: {
        // Keep dependencies cacheable across application changes. The terminal
        // and Mtone's optional highlighter should remain on-demand imports.
        manualChunks(id) {
          if (!id.includes("/node_modules/")) return;
          if (id.includes("/uplot/")) return "uplot";
          if (id.includes("/@xterm/")) return "xterm";
          if (id.includes("/@base-ui/")) return "base-ui";
          if (id.includes("/@bixlab/mtone/")) return id.endsWith("/index.js") ? "mtone" : undefined;
          return "vendor";
        },
      },
    },
  },
});
