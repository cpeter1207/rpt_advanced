import { defineConfig } from "vite";

export default defineConfig({
  base: "./",
  esbuild: { jsx: "automatic" },
  optimizeDeps: { include: ["@guidepup/virtual-screen-reader/browser.js"] },
});
