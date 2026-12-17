import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
// @ts-expect-error type error without @types/node package
import process from "node:process";
// @ts-expect-error type error without @types/node package
import path from "node:path";
// @ts-expect-error type error without @types/node package
import { fileURLToPath } from "node:url";
const host = process.env.TAURI_DEV_HOST;
const dshBridge = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "src/views/research/dsh-bridge");

// https://vite.dev/config/
export default defineConfig(() => ({
  plugins: [react()],
  resolve: {
    alias: {
      "@deepseek-ai/dsh-client-ui-primitives": path.join(dshBridge, "stubs-primitives.tsx"),
      "@deepseek-ai/dsh-util-workspace-path": path.join(dshBridge, "stubs-workspace.ts"),
      "simple-icons": path.join(dshBridge, "stubs-simple-icons.ts"),
      "diff": path.join(dshBridge, "stubs-diff.ts"),
    },
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `src-tauri`
      // `target` 里躺着构建产物、无头浏览器 profile 等会被独占的文件，
      // 让 watcher 去 watch 它们会 EBUSY 并直接把 dev server 打挂
      ignored: ["**/src-tauri/**", "**/target/**"],
    },
  },
}));
