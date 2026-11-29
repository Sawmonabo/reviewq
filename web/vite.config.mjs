import { fileURLToPath } from "node:url";
import { defineConfig, normalizePath } from "vite";
import react from "@vitejs/plugin-react";

const validators = normalizePath(
  fileURLToPath(new URL("./src/api/generated/validators", import.meta.url)),
);

export default defineConfig({
  plugins: [react()],
  build: {
    rolldownOptions: {
      input: {
        app: fileURLToPath(new URL("./index.html", import.meta.url)),
        drawing: fileURLToPath(new URL("./diagram-producer.html", import.meta.url)),
      },
      treeshake: {
        moduleSideEffects: [
          {
            // Generated validators declare local values and functions, and each also sets its
            // own `validateN.evaluated`, which only that validator and its callers read. Marking
            // them free of side effects still only drops unused validators: in a production
            // build every kept validator keeps its assignment, and the bundled validators run.
            test: new RegExp(`^${RegExp.escape(validators)}(?:\\.mjs|/.+\\.mjs)$`),
            sideEffects: false,
          },
        ],
      },
    },
  },
  server: { host: "127.0.0.1" },
});
