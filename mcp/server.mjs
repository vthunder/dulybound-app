// dulybound-mcp: the hosted connector. Serves the agreements tools over MCP
// (Streamable HTTP) for agents Dulybound runs for people.
//
// A client adds https://mcp.dulybound.org by its address. Without a token
// it is answered 401 with the protected-resource metadata, which names
// Dulybound as the authorization server (oauth.rs there): the client
// registers, the person allows it on Dulybound's connect page, and the
// client comes back with a bearer token. Each token is turned into its agent
// by Dulybound's internal call (hosted.rs there), cached for a minute, so a
// token withdrawn on My agents stops working within a minute.
//
// One MCP session is one agreements-mcp server (`createAgreementsServer`,
// hosted mode) for the token's agent, its identity file and state under
// DATA_DIR/agents/<agent id>/. A session idle for 30 minutes is closed.
//
// A tool call that runs long (`await_change` waits up to 30 minutes) is kept
// alive with a progress notification every 10 seconds, when the client gave
// a progress token: Claude Code ends a remote call that is silent too long.
//
// Settings (env):
//   PORT                   where to listen (dokku sets 5000)
//   MCP_ORIGIN             this server's public origin (https://mcp.dulybound.org)
//   DULYBOUND_ORIGIN       Dulybound, the authorization server and manager
//   DULYBOUND_INTERNAL     where to make the internal call, if not DULYBOUND_ORIGIN
//   DULYBOUND_MCP_SECRET   what the internal call presents
//   DATA_DIR               agents' state (a storage mount; default ./data)
//   and the agreements tools' own: SBO_DAEMON, SBO_REPO, AGREEMENTS_INDEX,
//   AGREEMENTS_RELAY, AGREEMENTS_COMMUNITY, BROWSERID_BROKER.

import http from "node:http";
import { randomUUID, createHash } from "node:crypto";
import { mkdirSync, writeFileSync, renameSync } from "node:fs";
import { join, resolve } from "node:path";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import { createAgreementsServer } from "@browserid-ng/agreements-mcp";
import { fromCredentials } from "@browserid-ng/agreements";

const PASSED_ON = ["SBO_DAEMON", "SBO_REPO", "AGREEMENTS_INDEX", "AGREEMENTS_RELAY", "AGREEMENTS_COMMUNITY", "BROWSERID_BROKER"];

export function settings(env = process.env) {
  const origin = (v, d) => (v || d).replace(/\/+$/, "");
  const dulybound = origin(env.DULYBOUND_ORIGIN, "http://localhost:7895");
  return {
    port: Number(env.PORT || 7896),
    mcpOrigin: origin(env.MCP_ORIGIN, `http://localhost:${env.PORT || 7896}`),
    dulybound,
    internal: origin(env.DULYBOUND_INTERNAL, dulybound),
    secret: env.DULYBOUND_MCP_SECRET || "",
    dataDir: resolve(env.DATA_DIR || "data"),
    toolsEnv: Object.fromEntries(PASSED_ON.filter((k) => env[k]).map((k) => [k, env[k]])),
    cacheMs: Number(env.TOKEN_CACHE_MS || 60_000),
    idleMs: Number(env.SESSION_IDLE_MS || 30 * 60_000),
    heartbeatMs: Number(env.HEARTBEAT_MS || 10_000),
  };
}

const json = (res, status, body, headers = {}) => {
  res.writeHead(status, { "content-type": "application/json", ...headers });
  res.end(JSON.stringify(body));
};

/** Write a file whole or not at all. */
function writeAtomic(file, text) {
  const tmp = `${file}.${process.pid}.tmp`;
  writeFileSync(tmp, text, { mode: 0o600 });
  renameSync(tmp, file);
}

export function createApp(cfg, { http: fetchImpl = fetch, log = console } = {}) {
  const tokens = new Map(); // sha256(token) -> { at, answer }
  const sessions = new Map(); // session id -> { transport, server, agentId, seen }
  const resourceMetadata = `${cfg.mcpOrigin}/.well-known/oauth-protected-resource`;

  const unauthorized = (res, description) =>
    json(res, 401, { error: "invalid_token", error_description: description }, {
      "www-authenticate": `Bearer resource_metadata="${resourceMetadata}", error="invalid_token", error_description="${description}"`,
    });

  /** The agent a token is for: { ok, status, agent } from the internal call, cached. */
  async function agentFor(token) {
    const key = createHash("sha256").update(token).digest("hex");
    const hit = tokens.get(key);
    if (hit && Date.now() - hit.at < cfg.cacheMs) return hit.answer;
    const r = await fetchImpl(`${cfg.internal}/internal/mcp/agent`, {
      method: "POST",
      headers: { "content-type": "application/json", authorization: `Bearer ${cfg.secret}` },
      body: JSON.stringify({ token }),
    });
    const body = await r.json().catch(() => ({}));
    const answer = { status: r.status, body };
    // Only answers about the token are kept; a failure of the call is not.
    if (r.status === 200 || r.status === 401 || r.status === 403) tokens.set(key, { at: Date.now(), answer });
    if (tokens.size > 10_000) for (const [k, v] of tokens) if (Date.now() - v.at >= cfg.cacheMs) tokens.delete(k);
    return answer;
  }

  /** The agent's folder, with a fresh identity file made from what Dulybound handed. */
  function prepare(found) {
    const dir = join(cfg.dataDir, "agents", String(found.agent_id));
    mkdirSync(join(dir, "terms"), { recursive: true, mode: 0o700 });
    const identity = join(dir, "identity.json");
    writeAtomic(identity, JSON.stringify(fromCredentials(found.credentials, found.device_key), null, 2));
    return { dir, identity };
  }

  /** Keep a long tool call alive: progress every heartbeatMs until it answers. */
  function withHeartbeat(transport) {
    const beating = new Map(); // request id -> interval
    const onmessage = transport.onmessage;
    transport.onmessage = (msg, extra) => {
      const token = msg?.method === "tools/call" ? msg.params?._meta?.progressToken : undefined;
      if (token !== undefined && msg.id !== undefined) {
        let n = 0;
        const t = setInterval(() => {
          n += 1;
          transport
            .send({ jsonrpc: "2.0", method: "notifications/progress", params: { progressToken: token, progress: n, message: "still working" } }, { relatedRequestId: msg.id })
            .catch(() => { clearInterval(t); beating.delete(msg.id); });
        }, cfg.heartbeatMs);
        t.unref?.();
        beating.set(msg.id, t);
      }
      return onmessage?.(msg, extra);
    };
    const send = transport.send.bind(transport);
    transport.send = (msg, options) => {
      if (msg && "id" in msg && ("result" in msg || "error" in msg) && beating.has(msg.id)) {
        clearInterval(beating.get(msg.id));
        beating.delete(msg.id);
      }
      return send(msg, options);
    };
    const onclose = transport.onclose;
    transport.onclose = () => { for (const t of beating.values()) clearInterval(t); beating.clear(); onclose?.(); };
  }

  async function openSession(found) {
    const { dir, identity } = prepare(found);
    const env = { ...cfg.toolsEnv, AGREEMENTS_IDENTITY: identity, AGREEMENTS_TERMS_DIR: join(dir, "terms") };
    const server = createAgreementsServer({ env, hosted: true });
    const transport = new StreamableHTTPServerTransport({
      sessionIdGenerator: () => randomUUID(),
      onsessioninitialized: (id) => sessions.set(id, { transport, server, agentId: found.agent_id, seen: Date.now() }),
    });
    transport.onclose = () => { if (transport.sessionId) sessions.delete(transport.sessionId); };
    await server.connect(transport);
    withHeartbeat(transport);
    return transport;
  }

  const sweep = setInterval(() => {
    for (const [id, s] of sessions) {
      if (Date.now() - s.seen > cfg.idleMs) { sessions.delete(id); s.transport.close().catch(() => {}); }
    }
  }, 60_000);
  sweep.unref?.();

  async function handle(req, res) {
    const url = new URL(req.url, cfg.mcpOrigin);
    if (url.pathname === "/healthz") return json(res, 200, { ok: true, sessions: sessions.size });
    if (url.pathname.startsWith("/.well-known/oauth-protected-resource")) {
      return json(res, 200, {
        resource: cfg.mcpOrigin,
        authorization_servers: [cfg.dulybound],
        bearer_methods_supported: ["header"],
        scopes_supported: ["agent"],
        resource_name: "Dulybound",
        resource_documentation: `${cfg.dulybound}/how-it-works`,
      }, { "access-control-allow-origin": "*" });
    }
    // Some clients look for the authorization server's metadata here.
    if (url.pathname === "/.well-known/oauth-authorization-server") {
      res.writeHead(307, { location: `${cfg.dulybound}/.well-known/oauth-authorization-server` });
      return res.end();
    }
    if (url.pathname !== "/" && url.pathname !== "/mcp") return json(res, 404, { error: "not_found" });
    if (req.method === "GET" && !req.headers.authorization && !req.headers["mcp-session-id"] && (req.headers.accept || "").includes("text/html")) {
      res.writeHead(302, { location: `${cfg.dulybound}/how-it-works` });
      return res.end();
    }

    const bearer = (req.headers.authorization || "").match(/^Bearer\s+(\S+)$/i)?.[1];
    if (!bearer) return unauthorized(res, "Connect to Dulybound to use its tools.");
    let found;
    try {
      found = await agentFor(bearer);
    } catch (e) {
      log.error?.(`[dulybound-mcp] the internal call failed: ${e.message}`);
      return json(res, 503, { error: "unavailable", error_description: "Dulybound could not be reached. Try again in a moment." });
    }
    if (found.status === 401) return unauthorized(res, "The token is not live. Connect again.");
    if (found.status === 403) return json(res, 403, { error: found.body.reason || "forbidden", error_description: found.body.error || "This agent may not act." });
    if (found.status !== 200) return json(res, 503, { error: "unavailable", error_description: "Dulybound could not be reached. Try again in a moment." });

    let body;
    if (req.method === "POST") {
      let raw = "";
      for await (const c of req) { raw += c; if (raw.length > 4_000_000) return json(res, 413, { error: "too_large" }); }
      try { body = raw ? JSON.parse(raw) : undefined; } catch { return json(res, 400, { jsonrpc: "2.0", error: { code: -32700, message: "Parse error" }, id: null }); }
    }
    const sid = req.headers["mcp-session-id"];
    let transport;
    if (sid) {
      const s = sessions.get(sid);
      if (!s) return json(res, 404, { jsonrpc: "2.0", error: { code: -32001, message: "Session not found: start a new one" }, id: null });
      // A session is its agent's: another token for another agent may not use it.
      if (s.agentId !== found.body.agent_id) return json(res, 403, { error: "forbidden", error_description: "This session belongs to another agent." });
      s.seen = Date.now();
      transport = s.transport;
    } else if (req.method === "POST" && (Array.isArray(body) ? body : [body]).some((m) => m?.method === "initialize")) {
      transport = await openSession(found.body);
    } else {
      return json(res, 400, { jsonrpc: "2.0", error: { code: -32000, message: "No session: initialize first" }, id: null });
    }
    await transport.handleRequest(req, res, body);
  }

  const server = http.createServer((req, res) => {
    handle(req, res).catch((e) => {
      log.error?.(`[dulybound-mcp] ${req.method} ${req.url}: ${e.stack || e.message}`);
      if (!res.headersSent) json(res, 500, { error: "internal" });
      else res.end();
    });
  });
  server.on("close", () => { clearInterval(sweep); for (const s of sessions.values()) s.transport.close().catch(() => {}); sessions.clear(); });
  return { server, sessions, tokens };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const cfg = settings();
  if (!cfg.secret) console.error("[dulybound-mcp] DULYBOUND_MCP_SECRET is not set: every token will be refused");
  const { server } = createApp(cfg);
  server.listen(cfg.port, () => console.error(`dulybound-mcp on :${cfg.port}, serving ${cfg.mcpOrigin} for ${cfg.dulybound}, state in ${cfg.dataDir}`));
}
