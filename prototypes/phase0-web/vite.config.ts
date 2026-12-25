import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const outDir = process.env.BUILD_OUT_DIR || "/data/pilotd/dev/tmp/5/build/web";

export default defineConfig({
  plugins: [react()],
  build: {
    outDir,
    emptyOutDir: true,
    rollupOptions: {
      output: {
        manualChunks: {
          uplot: ["uplot"],
        },
      },
    },
  },
});
