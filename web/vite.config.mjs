import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  build: {
    rolldownOptions: {
      input: {
        app: fileURLToPath(new URL("./index.html", import.meta.url)),
        drawing: fileURLToPath(new URL("./diagram-producer.html", import.meta.url)),
      },
    },
  },
  server: { host: "127.0.0.1" },
});
