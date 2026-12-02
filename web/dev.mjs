import { once } from "node:events";
import { createServer } from "node:http";
import { createServer as createViteServer } from "vite";

// Vite's own listener probes the wildcard addresses before it binds, and on WSL that probe can
// reserve the port. So this binds loopback once and runs Vite on it; vite.config.mjs holds the
// rest of the dev server (its guard, the proxy, the headers and the file rule).
const webPort = port(process.env.REVIEWQ_WEB_PORT ?? "5173");
const http = createServer();
const vite = await createViteServer({
  root: import.meta.dirname,
  server: { middlewareMode: { server: http }, ws: { server: http } },
});

let stopping = false;
try {
  const listening = once(http, "listening");
  http.listen(webPort, "127.0.0.1");
  await listening;
  http.on("request", vite.middlewares);
  process.once("SIGINT", () => void close());
  process.once("SIGTERM", () => void close());
  console.log(`ReviewQ http://127.0.0.1:${http.address().port}/`);
} catch (error) {
  await close();
  throw error;
}

async function close() {
  if (stopping) return;
  stopping = true;
  try {
    await vite.close();
  } finally {
    http.closeAllConnections();
    http.close();
  }
}

function port(value) {
  if (
    !/^(?:0|[1-9]\d{3,4})$/.test(value) ||
    Number(value) < (value === "0" ? 0 : 1024) ||
    Number(value) > 65535
  )
    throw new Error("Ports must be 0 or an unprivileged TCP port (1024–65535).");
  return Number(value);
}
