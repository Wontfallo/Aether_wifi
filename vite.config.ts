import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import os from "node:os";
import path from "node:path";

// @ts-expect-error process is a nodejs global
const host = process.env.TAURI_DEV_HOST;
// Isolate Vite's dep-optimization cache per UID so `sudo ./aether.sh` and
// unprivileged `npm run dev` never collide on root-owned `node_modules/.vite`.
// @ts-expect-error process is a nodejs global
const uid = typeof process.getuid === "function" ? process.getuid() : "user";
const cacheDir = path.join(os.tmpdir(), `aether-vite-cache-${uid}`);

// https://vite.dev/config/
export default defineConfig(async () => ({
  plugins: [react()],
  cacheDir,

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    proxy: {
      "/api": {
        target: `http://127.0.0.1:${process.env.AETHER_PORT || 1421}`,
        changeOrigin: true,
        ws: true,
      },
    },
    hmr: host
      ? {
        protocol: "ws",
        host,
        port: 1421,
      }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `src-tauri` and runtime `.pcap` capture outputs
      ignored: ["**/src-tauri/**", "**/captures/**", "**/*.pcap"],
    },
  },
}));
