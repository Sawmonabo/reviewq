import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The dev server's backend: unset (or empty) serves the browser alone, and every API call answers
// 503. Writes stay refused unless REVIEWQ_READ_ONLY=0 and the backend says it runs in the
// foreground, so neither the installed nor a validation service is ever written.
const backend = process.env.REVIEWQ_BACKEND || undefined;
const readOnly = process.env.REVIEWQ_READ_ONLY !== "0";
const ID_SEGMENT = "(?:[A-Za-z0-9_.!~*'()-]|%[0-9a-fA-F]{2})+";
const QUOTE_RESOLUTION = new RegExp(
  `^/api/v1/runs/${ID_SEGMENT}/report/versions/${ID_SEGMENT}/quote/resolve$`,
);
const READ_ONLY_TEXT = "The development frontend is in read-only mode.";
const UNAVAILABLE_TEXT = "The development backend is starting or needs a successful build.";
const PROVIDER_LISTS = '<script type="application/json" id="provider-lists"></script>';

export default defineConfig(({ command }) => ({
  plugins: [
    react(),
    {
      name: "reviewq-dev-guard",
      apply: "serve",
      configureServer: guard,
      transformIndexHtml: fillProviderLists,
    },
  ],
  build: {
    rolldownOptions: {
      input: {
        app: fileURLToPath(new URL("./index.html", import.meta.url)),
        drawing: fileURLToPath(new URL("./diagram-producer.html", import.meta.url)),
      },
    },
  },
  server: command === "serve" ? devServer() : { host: "127.0.0.1" },
}));

function devServer() {
  if (backend && !/^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/.test(backend))
    throw new Error("Set REVIEWQ_BACKEND to a loopback address such as http://127.0.0.1:8790.");
  return {
    host: "127.0.0.1",
    fs: { strict: true, allow: [fileURLToPath(new URL(".", import.meta.url))] },
    headers: { "X-Frame-Options": "DENY", "Cross-Origin-Opener-Policy": "same-origin" },
    proxy: backend ? { "/api/v1/": { target: backend, changeOrigin: true, configure } } : undefined,
  };
}

// Runs before Vite's own middlewares, and so before the proxy. dev.mjs binds the loopback port.
function guard(server) {
  server.middlewares.use((request, response, next) => {
    const origin = `http://127.0.0.1:${request.socket.localPort}`;
    const host = request.headersDistinct.host;
    const origins = request.headersDistinct.origin;
    if (
      host?.length !== 1 ||
      host[0] !== new URL(origin).host ||
      (origins && (origins.length !== 1 || origins[0] !== origin))
    )
      return fail(
        response,
        403,
        "forbidden",
        "Open the development frontend at its loopback address.",
      );
    const path = request.url?.split("?", 1)[0] ?? "/";
    if (!path.startsWith("/api/")) return next();
    if (!path.startsWith("/api/v1/"))
      return fail(response, 404, "not_found", "Unknown ReviewQ API path.");
    if (!backend) return fail(response, 503, "unavailable", UNAVAILABLE_TEXT);
    const allowedWhenReadOnly =
      ["GET", "HEAD", "OPTIONS"].includes(request.method) ||
      (request.method === "POST" &&
        origins &&
        QUOTE_RESOLUTION.test(path) &&
        new URL(path, origin).pathname === path);
    if (allowedWhenReadOnly) return next();
    if (readOnly) return fail(response, 403, "forbidden", READ_ONLY_TEXT);
    // Asked per write, because another service can take the port between two writes.
    void foreground().then((yes) =>
      yes ? next() : fail(response, 403, "forbidden", READ_ONLY_TEXT),
    );
  });
}

async function foreground() {
  try {
    const reply = await fetch(`${backend}/api/v1/system`, { signal: AbortSignal.timeout(5000) });
    return reply.ok && (await reply.json())?.data?.mode === "foreground";
  } catch {
    return false;
  }
}

// The page gets the provider lists the service writes into the page it serves.
async function fillProviderLists(html) {
  if (!backend) return html;
  let lists;
  try {
    const reply = await fetch(`${backend}/api/v1/providers`, {
      signal: AbortSignal.timeout(5000),
    });
    lists = reply.ok ? (await reply.json())?.data : undefined;
  } catch {
    return html;
  }
  if (!lists) return html;
  const text = JSON.stringify(lists).replaceAll("<", "\\u003c");
  return html.replace(
    PROVIDER_LISTS,
    `<script type="application/json" id="provider-lists">${text}</script>`,
  );
}

function configure(proxy) {
  proxy.on("proxyReq", (outbound, request) => {
    const origin = `http://${request.headers.host}`;
    const target = `http://${outbound.getHeader("host")}`;
    if (request.headers.origin === origin) outbound.setHeader("origin", target);
    const referer = request.headers.referer;
    if (referer?.startsWith(`${origin}/`))
      outbound.setHeader("referer", `${target}${referer.slice(origin.length)}`);
    else outbound.removeHeader("referer");
  });
  // Registered before Vite's own listener, which then finds the reply already started.
  proxy.on("error", (_error, _request, response) => {
    if ("writeHead" in response && !response.headersSent)
      fail(response, 503, "unavailable", UNAVAILABLE_TEXT);
  });
}

function fail(response, status, code, message) {
  response.writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store" });
  response.end(JSON.stringify({ error: { code, message, retryable: status >= 500 } }));
}
