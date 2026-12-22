import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwind from "@tailwindcss/vite";
import { viteSingleFile } from "vite-plugin-singlefile";
import { fileURLToPath } from "node:url";
export default defineConfig(({ mode }) => ({
  plugins: [
    react(),
    tailwind(),
    ...(mode === "concepts" ? [viteSingleFile()] : []),
  ],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  build: {
    outDir: mode === "concepts" ? "preview" : "dist",
    target: "es2022",
    assetsInlineLimit: mode === "concepts" ? 10000000 : 0,
  },
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
}));
