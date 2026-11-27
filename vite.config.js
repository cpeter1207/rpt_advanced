import { defineConfig } from "vite";

export default defineConfig({
  base: "./",
  build: { license: { fileName: "licenses.md" } },
  esbuild: { jsx: "automatic" },
  optimizeDeps: { include: ["@guidepup/virtual-screen-reader/browser.js"] },
});
