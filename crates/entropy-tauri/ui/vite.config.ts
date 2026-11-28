import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { resolve } from "node:path";

export default defineConfig(({ command, mode }) => ({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { "@": resolve(__dirname, "src") },
  },
  build: {
    target: "es2022",
    rollupOptions: {
      input: {
        main: resolve(__dirname, "index.html"),
        wheel: resolve(__dirname, "wheel.html"),
        metadata: resolve(__dirname, "metadata.html"),
        operation: resolve(__dirname, "operation.html"),
        "image-editor": resolve(__dirname, "image-editor.html"),
        "pdf-organizer": resolve(__dirname, "pdf-organizer.html"),
        shelf: resolve(__dirname, "shelf.html"),
        ...(command === "serve" || mode === "development" ? { demo: resolve(__dirname, "demo.html") } : {}),
      },
    },
  },
  server: {
    port: 1420,
    strictPort: true,
    fs: {
      // The shelf inlines the bundled symbolic icons from the repository's data/icons.
      allow: [resolve(__dirname, "../../..")],
    },
  },
}));
