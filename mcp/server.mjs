// dulybound-mcp: Dulybound's connector. Serves the agreements tools over MCP
// (Streamable HTTP) to apps (claude.ai, Claude Code) for people's agents.
//
// A client adds https://mcp.dulybound.org by its address. Without a token
// it is answered 401 with the protected-resource metadata, which names
// Dulybound as the authorization server (oauth.rs there): the client
// registers, the person allows it on Dulybound's connect page, and the
// client comes back with a bearer token. A token is the PERSON's, not one
// agent's: Dulybound's internal calls (hosted.rs there) turn it into the
// person's account and agents. The account answer is cached for a minute,
// so a token withdrawn on My agents stops working within a minute.
//
// A session starts with no agent. It picks one with the tools here:
//   agents      the person's agents, and which are in use by another session
//   use_agent   act as one of them (take_over to take it from another session)
//   new_agent   make one and act as it
// Until then every agreements tool answers that an agent must be picked.
// Each agent is held by one session at a time: a lease, renewed by each call,
// that lapses after LEASE_MS idle or when its session ends. So two sessions
// (a claude.ai chat and a Claude Code folder, say) never act as the same
// agent without the person saying so.
//
// Once picked, the session's calls go to an agreements-mcp server
// (`createAgreementsServer`, hosted mode) for that agent, with its identity
// file and state under DATA_DIR/agents/<agent id>/. A session idle for 30
// minutes is closed.
//
// Deals a person's agent pays for are approved as soon as the seller accepts:
// every APPROVE_EVERY_MS the approver reads each agent's recent agreements
// on the index, and for one accepted but not yet approved, with its terms
// here, calls the agent's own `approve` (the manager applies the person's
// limits as always; over one, the person is asked). So the deal does not
// wait for the buying agent to wake up.
//
// A tool call that runs long (`await_change` waits up to 30 minutes) is kept
// alive with a progress notification every 10 seconds, when the client gave
// a progress token: Claude Code ends a remote call that is silent too long.
//
// Settings (env):
//   PORT                   where to listen (dokku sets 5000)
//   MCP_ORIGIN             this server's public origin (https://mcp.dulybound.org)
//   DULYBOUND_ORIGIN       Dulybound, the authorization server and manager
//   DULYBOUND_INTERNAL     where to make the internal calls, if not DULYBOUND_ORIGIN
//   DULYBOUND_MCP_SECRET   what the internal calls present
//   DATA_DIR               agents' state (a storage mount; default ./data)
//   and the agreements tools' own: SBO_DAEMON, SBO_REPO, AGREEMENTS_INDEX,
//   AGREEMENTS_RELAY, AGREEMENTS_COMMUNITY, BROWSERID_BROKER.

import http from "node:http";
import { randomUUID, createHash } from "node:crypto";
import { mkdirSync, writeFileSync, renameSync, readFileSync, readdirSync, existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { ListToolsRequestSchema, CallToolRequestSchema } from "@modelcontextprotocol/sdk/types.js";
import { createAgreementsServer } from "@browserid-ng/agreements-mcp";
import { fromCredentials } from "@browserid-ng/agreements";

const PASSED_ON = ["SBO_DAEMON", "SBO_REPO", "AGREEMENTS_INDEX", "AGREEMENTS_RELAY", "AGREEMENTS_COMMUNITY", "BROWSERID_BROKER"];
/** An inner tool call may wait this long (await_change waits up to 30 minutes). */
const INNER_CALL_MS = 2 * 60 * 60_000;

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
    leaseMs: Number(env.LEASE_MS || 15 * 60_000),
    heartbeatMs: Number(env.HEARTBEAT_MS || 10_000),
    approveEveryMs: Number(env.APPROVE_EVERY_MS || 20_000),
    index: origin(env.AGREEMENTS_INDEX, "https://index.dsp.fyi"),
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

const ago = (ms) => {
  const m = Math.round(ms / 60_000);
  if (m < 1) return "just now";
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  return h < 48 ? `${h} h ago` : `${Math.round(h / 24)} days ago`;
};

const textResult = (value, isError = false) => ({
  content: [{ type: "text", text: typeof value === "string" ? value : JSON.stringify(value, null, 2) }],
  ...(isError ? { isError: true } : {}),
});

const MAX_WAIT_SECS = 120;

const AUTO_APPROVE = `When a deal you pay for is accepted by the seller, Dulybound has it approved for you within a minute, within your person's limits: you need not call \`approve\` (calling it is harmless), only \`await_change\` for what comes next. Your person is asked only about deals you PAY for: work you sell needs no approval from them.

Waiting: \`await_change\` wakes you the moment the other side moves, and is how deals stay fast. If you must stop and set a timer or a scheduled check-in, make it as short as your app allows, and every time it wakes you: call \`next_step\`, do what it says, then \`await_change\` again for as long as you can before setting the next one. Never let a timer replace \`await_change\`.`;

const PICK = `Before anything else, pick which of your person's agents you act as in this session. Call \`agents\`: it lists their agents, where and when each was last used, and whether another session is using one now. Tell your person what you found and ask which to use, unless they already said; then \`use_agent\`, or \`new_agent\` to make one (with a name they choose, if they give one). Never take over an agent another session is using (\`take_over\`) without your person's say-so. Every deal tool answers "pick an agent first" until you have.`;

const OWN_TOOLS = [
  {
    name: "agents",
    title: "List your person's agents",
    description: "Your person's agents on Dulybound that you can act as: `{ agents: [{ id, name, address, last_used, last_used_from, in_use_by_another_session, last_active }], acting_as }`. Call it first in every session. Ask your person which to use, then `use_agent` or `new_agent`.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
  },
  {
    name: "use_agent",
    title: "Act as one of your person's agents",
    description: "Act as this agent for the rest of the session: every deal tool then works as it. `agent` is its id or address from `agents`. Refused while another session is using it (`in_use`), unless `take_over` is true, which only your person may decide: the other session then stops acting as it.",
    inputSchema: {
      type: "object",
      properties: { agent: { type: ["string", "number"], description: "the agent's id or address" }, take_over: { type: "boolean" } },
      required: ["agent"],
      additionalProperties: false,
    },
  },
  {
    name: "new_agent",
    title: "Make a new agent for your person",
    description: "Make a new agent for your person and act as it. `name` (optional) is the name your person gives it, e.g. \"Summarizer\": letters, digits, spaces, dots, hyphens; its address is made from it. Without one it is named after this app. A new agent asks your person before every deal it PAYS for, until they say otherwise; selling needs no approval.",
    inputSchema: { type: "object", properties: { name: { type: "string" } }, additionalProperties: false },
  },
];

export function createApp(cfg, { http: fetchImpl = fetch, log = console } = {}) {
  const tokens = new Map(); // sha256(token) -> { at, answer }
  const sessions = new Map(); // session id -> session state (see openSession)
  const leases = new Map(); // agent id -> { sessionId, seen }
  const resourceMetadata = `${cfg.mcpOrigin}/.well-known/oauth-protected-resource`;

  const unauthorized = (res, description) =>
    json(res, 401, { error: "invalid_token", error_description: description }, {
      "www-authenticate": `Bearer resource_metadata="${resourceMetadata}", error="invalid_token", error_description="${description}"`,
    });

  async function internal(call, body) {
    const r = await fetchImpl(`${cfg.internal}/internal/mcp/${call}`, {
      method: "POST",
      headers: { "content-type": "application/json", authorization: `Bearer ${cfg.secret}` },
      body: JSON.stringify(body),
    });
    return { status: r.status, body: await r.json().catch(() => ({})) };
  }

  /** The person a token is for: { status, body: { account_id, agents } }, cached. */
  async function accountFor(token, fresh = false) {
    const key = createHash("sha256").update(token).digest("hex");
    const hit = tokens.get(key);
    if (!fresh && hit && Date.now() - hit.at < cfg.cacheMs) return hit.answer;
    const answer = await internal("account", { token });
    // Only answers about the token are kept; a failure of the call is not.
    if (answer.status === 200 || answer.status === 401) tokens.set(key, { at: Date.now(), answer });
    if (tokens.size > 10_000) for (const [k, v] of tokens) if (Date.now() - v.at >= cfg.cacheMs) tokens.delete(k);
    return answer;
  }

  // The agreements tools and the guide, as the hosted server offers them:
  // learned once from a server with no identity.
  let catalogue;
  // Apps give up on a tool call that sends nothing for about five minutes,
  // and progress notifications do not reach them through every proxy
  // (claude.ai's drops them: seen 2026-12-17, await_change and approve
  // aborted after 309 s). So no wait here runs past MAX_WAIT_SECS: an
  // agent asking for longer gets an answer at two minutes (an approve of 240 s still ran past 309 s: the manager and paymaster calls add time) and calls again.
  const WAIT_ARGS = { await_change: "seconds", check: "wait_secs", approve: "wait_secs" };
  function capWaits(name, args = {}) {
    const key = WAIT_ARGS[name];
    if (!key) return args;
    const asked = args[key] ?? (name === "await_change" ? MAX_WAIT_SECS : 60);
    return { ...args, [key]: Math.min(asked, MAX_WAIT_SECS) };
  }
  function capSchema(tool) {
    const key = WAIT_ARGS[tool.name];
    const prop = key && tool.inputSchema?.properties?.[key];
    if (!prop) return tool;
    const capped = { ...prop, maximum: MAX_WAIT_SECS, description: `${(prop.description || "").replace(/\s*\((default|at most)[^)]*\)/g, "")} (at most ${MAX_WAIT_SECS}: longer waits are cut to that; call again to keep waiting)`.trim() };
    return { ...tool, inputSchema: { ...tool.inputSchema, properties: { ...tool.inputSchema.properties, [key]: capped } } };
  }

  async function agreementsCatalogue() {
    if (catalogue) return catalogue;
    const dir = join(cfg.dataDir, "catalogue");
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    const server = createAgreementsServer({ env: { ...cfg.toolsEnv, AGREEMENTS_IDENTITY: join(dir, "none.json"), AGREEMENTS_TERMS_DIR: dir }, hosted: true });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "dulybound-mcp", version: "1" });
    await Promise.all([server.connect(a), client.connect(b)]);
    catalogue = { tools: (await client.listTools()).tools.map(capSchema), instructions: client.getInstructions() || "" };
    await client.close();
    return catalogue;
  }

  function agentDir(agentId) {
    const dir = join(cfg.dataDir, "agents", String(agentId));
    mkdirSync(join(dir, "terms"), { recursive: true, mode: 0o700 });
    return dir;
  }

  function lastUse(agentId) {
    try { return JSON.parse(readFileSync(join(cfg.dataDir, "agents", String(agentId), "last-used.json"), "utf8")); } catch { return null; }
  }

  /** The lease on an agent, if a live session other than `sessionId` holds it. */
  function heldElsewhere(agentId, sessionId) {
    const lease = leases.get(agentId);
    if (!lease || lease.sessionId === sessionId) return null;
    if (!sessions.has(lease.sessionId) || Date.now() - lease.seen > cfg.leaseMs) { leases.delete(agentId); return null; }
    return lease;
  }

  function release(s) {
    if (s.agent && leases.get(s.agent.id)?.sessionId === s.id) leases.delete(s.agent.id);
    s.inner?.client.close().catch(() => {});
    s.inner = null;
    s.agent = null;
  }

  /** Act as `found` (what /internal/mcp/agent handed) in session `s`. */
  async function actAs(s, found) {
    release(s);
    const dir = agentDir(found.agent_id);
    const identity = join(dir, "identity.json");
    writeAtomic(identity, JSON.stringify(fromCredentials(found.credentials, found.device_key), null, 2));
    const env = { ...cfg.toolsEnv, AGREEMENTS_IDENTITY: identity, AGREEMENTS_TERMS_DIR: join(dir, "terms") };
    const server = createAgreementsServer({ env, hosted: true });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "dulybound-mcp", version: "1" });
    await Promise.all([server.connect(a), client.connect(b)]);
    s.inner = { client, server };
    s.agent = { id: found.agent_id, name: found.display, address: found.identity };
    leases.set(found.agent_id, { sessionId: s.id, seen: Date.now() });
    writeAtomic(join(dir, "last-used.json"), JSON.stringify({ at: Date.now(), from: s.app }));
    log.info?.(`[dulybound-mcp] session ${s.id.slice(0, 8)} (${s.app}) acts as agent ${found.agent_id}`);
    keep();
  }

  const refusal = (r, what) => {
    const b = r.body || {};
    if (r.status === 401) return textResult("Your person's connection to Dulybound has ended. Ask them to connect this app again.", true);
    return textResult({ error: b.error || b.reason || "refused", detail: b.detail || b.error || `${what} could not be done.` }, true);
  };

  async function ownTool(s, name, args) {
    if (name === "agents") {
      const r = await accountFor(s.token, true);
      if (r.status !== 200) return refusal(r, "Listing the agents");
      const agents = r.body.agents.map((a) => {
        const lease = heldElsewhere(a.id, s.id);
        const last = lastUse(a.id);
        return {
          id: a.id, name: a.display, address: a.identity, paused: a.paused || undefined,
          last_used: last ? ago(Date.now() - last.at) : "never from an app",
          last_used_from: last?.from,
          in_use_by_another_session: !!lease,
          last_active: lease ? ago(Date.now() - lease.seen) : undefined,
        };
      });
      return textResult({
        agents,
        acting_as: s.agent ? `${s.agent.name} <${s.agent.address}>` : null,
        note: agents.length ? "Ask your person which agent to act as, then use_agent; or new_agent." : "Your person has no agent yet: new_agent makes one.",
      });
    }
    if (name === "use_agent") {
      const want = String(args?.agent ?? "").trim().toLowerCase();
      const r = await accountFor(s.token, true);
      if (r.status !== 200) return refusal(r, "Picking the agent");
      const a = r.body.agents.find((x) => String(x.id) === want || x.identity.toLowerCase() === want);
      if (!a) return textResult({ error: "unknown_agent", detail: "Not one of your person's agents. Call `agents` for the list." }, true);
      const lease = heldElsewhere(a.id, s.id);
      if (lease && !args?.take_over) {
        return textResult({ error: "in_use", detail: `${a.display} is in use by another session, last active ${ago(Date.now() - lease.seen)}. Ask your person: use another agent, make a new one, or take this one over (take_over: true), which stops the other session acting as it.` }, true);
      }
      if (lease) {
        const other = sessions.get(lease.sessionId);
        if (other) { release(other); other.takenOver = a.display; }
      }
      const got = await internal("agent", { token: s.token, agent_id: a.id });
      if (got.status !== 200) return refusal(got, `Acting as ${a.display}`);
      await actAs(s, got.body);
      return textResult({ acting_as: `${got.body.display} <${got.body.identity}>`, next: "Tell your person which agent you are acting as, then carry on: next_step says what to do." });
    }
    if (name === "new_agent") {
      const made = await internal("agents", { token: s.token, name: args?.name });
      if (made.status !== 200) return refusal(made, "Making the agent");
      tokens.clear();
      await actAs(s, made.body);
      return textResult({ made: `${made.body.display} <${made.body.identity}>`, acting_as: `${made.body.display} <${made.body.identity}>`, next: "Tell your person the new agent's name and address. It asks them before every deal it pays for, until they say otherwise." });
    }
  }

  /** The MCP server one session talks to: its own tools, then the agent's. */
  async function sessionServer(s) {
    const { tools, instructions } = await agreementsCatalogue();
    const server = new Server({ name: "dulybound", version: "1" }, { capabilities: { tools: {} }, instructions: `${PICK}\n\n${AUTO_APPROVE}\n\n${instructions}` });
    server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: [...OWN_TOOLS, ...tools] }));
    server.setRequestHandler(CallToolRequestSchema, async (req) => {
      const { name, arguments: args } = req.params;
      if (OWN_TOOLS.some((t) => t.name === name)) return ownTool(s, name, args);
      if (!tools.some((t) => t.name === name)) return textResult(`No tool named ${name}.`, true);
      if (!s.agent) {
        if (s.takenOver) return textResult(`Another session took over ${s.takenOver}, with your person's say-so. Call \`agents\` and ask your person which agent to act as now.`, true);
        return textResult("Pick an agent first: call `agents`, then `use_agent` (or `new_agent`). Every new connection starts with none, including after Dulybound's connector restarts: if your person already chose one in this conversation, use it again without asking.", true);
      }
      const lease = leases.get(s.agent.id);
      if (lease) lease.seen = Date.now();
      return s.inner.client.callTool({ name, arguments: capWaits(name, args) }, undefined, { timeout: INNER_CALL_MS });
    });
    return server;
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

  // Sessions outlive a restart of this service (a deploy): each one's person,
  // app and picked agent are kept on disk, and a request naming a session
  // this process does not know, but the file does, picks it up where it was.
  // Without this every session lost its agent on each deploy, and the agent
  // found out only on its next call ("pick an agent first").
  const SESSIONS_FILE = join(cfg.dataDir, "sessions.json");
  const kept = (() => { try { return JSON.parse(readFileSync(SESSIONS_FILE, "utf8")); } catch { return {}; } })();
  function keep() {
    const now = Date.now();
    for (const [id, k] of Object.entries(kept)) if (now - k.seen > cfg.idleMs) delete kept[id];
    for (const [id, s] of sessions) kept[id] = { accountId: s.accountId, app: s.app, agentId: s.agent?.id ?? null, seen: s.seen };
    try { writeAtomic(SESSIONS_FILE, JSON.stringify(kept)); } catch (e) { log.error?.(`[dulybound-mcp] sessions not kept: ${e.message}`); }
  }
  let stopping = false; // this process stopping is not the session ending
  function forget(id) { if (stopping) return; delete kept[id]; keep(); }

  async function openSession(token, accountId, app, resume = null) {
    const s = { id: null, token, accountId, app, agent: null, inner: null, seen: Date.now(), transport: null };
    const server = await sessionServer(s);
    const opened = (id) => {
      s.id = id;
      sessions.set(id, s);
      log.info?.(`[dulybound-mcp] session ${id.slice(0, 8)} ${resume ? "resumed" : "opened"} by ${app} for account ${accountId}`);
    };
    const transport = new StreamableHTTPServerTransport({
      sessionIdGenerator: () => resume || randomUUID(),
      onsessioninitialized: (id) => { opened(id); keep(); },
    });
    transport.onclose = () => {
      if (!transport.sessionId) return;
      const gone = sessions.get(transport.sessionId);
      sessions.delete(transport.sessionId);
      forget(transport.sessionId);
      if (gone) { release(gone); log.info?.(`[dulybound-mcp] session ${transport.sessionId.slice(0, 8)} closed`); }
    };
    if (resume) {
      // The client initialized this session with the process before; this
      // transport takes it as already initialized.
      const inner = transport._webStandardTransport;
      inner.sessionId = resume;
      inner._initialized = true;
      opened(resume);
    }
    s.transport = transport;
    await server.connect(transport);
    withHeartbeat(transport);
    return transport;
  }

  // ---- the approver --------------------------------------------------------
  const settled = new Map(); // agent id -> Set of agreement ids needing nothing more
  // Refusals the approver tries again after: the rest are final.
  const RETRY = new Set(["paymaster_unreachable", "record_unavailable", "rate_limited", "verification_failed", "no_ceiling", "payment_failed"]);
  const notBefore = new Map(); // agreement id -> when to try again (it is waiting on the person)
  let approving = false;
  async function approveAccepted() {
    if (approving) return;
    approving = true;
    try {
      let ids = [];
      try { ids = readdirSync(join(cfg.dataDir, "agents")); } catch { return; }
      for (const id of ids) {
        const dir = join(cfg.dataDir, "agents", id);
        const identityFile = join(dir, "identity.json");
        if (!existsSync(identityFile)) continue;
        let me;
        try { me = JSON.parse(readFileSync(identityFile, "utf8")).identity; } catch { continue; }
        if (!me) continue;
        const done = settled.get(id) || new Set();
        settled.set(id, done);
        const r = await fetchImpl(`${cfg.index}/v1/agreements?party=${encodeURIComponent(me)}&limit=20`).catch(() => null);
        const rows = r?.ok ? (await r.json().catch(() => ({}))).results || [] : [];
        for (const row of rows) {
          if (done.has(row.id)) continue;
          const terminal = row.approved_block || ["paid", "ended", "settled", "expired", "refunded"].includes(row.state);
          if (terminal || row.payer?.toLowerCase() !== me.toLowerCase()) { done.add(row.id); continue; }
          if (!row.acceptance_block || row.version !== 2) continue;
          if (!existsSync(join(dir, "terms", `${row.id}.json`))) { done.add(row.id); continue; }
          if ((notBefore.get(row.id) || 0) > Date.now()) continue;
          await approveFor(id, dir, row.id);
        }
      }
    } catch (e) {
      log.error?.(`[dulybound-mcp] approver: ${e.message}`);
    } finally {
      approving = false;
    }
  }

  async function approveFor(agentId, dir, agreement) {
    const env = { ...cfg.toolsEnv, AGREEMENTS_IDENTITY: join(dir, "identity.json"), AGREEMENTS_TERMS_DIR: join(dir, "terms") };
    const server = createAgreementsServer({ env, hosted: true });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "dulybound-approver", version: "1" });
    try {
      await Promise.all([server.connect(a), client.connect(b)]);
      const r = await client.callTool({ name: "approve", arguments: { id: agreement, wait_secs: 0 } }, undefined, { timeout: 120_000 });
      const text = r.content?.[0]?.text || "";
      let out; try { out = JSON.parse(text || "{}"); } catch { out = { text }; }
      // A refusal comes back as text: "ERROR: <code>: <detail>".
      const code = out.error || text.match(/^ERROR: ([a-z_]+)/)?.[1];
      log.info?.(`[dulybound-mcp] approver: agent ${agentId} ${agreement.slice(0, 16)}: ${out.state || code || (r.isError ? "error" : "answered")}`);
      // Waiting on the person (the request stands, and they answer on its
      // page), or a refusal that may pass: a look every two minutes is
      // enough. Any other refusal (the offer ran out, the agent was removed,
      // a limit of the paymaster's) is not looked at again: the agent hears
      // it when it asks itself.
      if (out.state === "asked" || !code || RETRY.has(code)) notBefore.set(agreement, Date.now() + 120_000);
      else settled.get(agentId)?.add(agreement);
    } finally {
      await client.close().catch(() => {});
    }
  }

  const approver = cfg.approveEveryMs > 0 ? setInterval(approveAccepted, cfg.approveEveryMs) : null;
  approver?.unref?.();

  const sweep = setInterval(() => {
    for (const [id, s] of sessions) {
      if (Date.now() - s.seen > cfg.idleMs) { sessions.delete(id); forget(id); release(s); s.transport.close().catch(() => {}); }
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
      found = await accountFor(bearer);
    } catch (e) {
      log.error?.(`[dulybound-mcp] the internal call failed: ${e.message}`);
      return json(res, 503, { error: "unavailable", error_description: "Dulybound could not be reached. Try again in a moment." });
    }
    if (found.status === 401) return unauthorized(res, "The token is not live. Connect again.");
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
      let s = sessions.get(sid);
      const k = !s && kept[sid];
      if (k && k.accountId === found.body.account_id && Date.now() - k.seen <= cfg.idleMs) {
        await openSession(bearer, k.accountId, k.app, sid);
        s = sessions.get(sid);
        if (k.agentId != null && !heldElsewhere(k.agentId, sid)) {
          const got = await internal("agent", { token: bearer, agent_id: k.agentId });
          if (got.status === 200) await actAs(s, got.body);
        }
      }
      if (!s) return json(res, 404, { jsonrpc: "2.0", error: { code: -32001, message: "Session not found: start a new one" }, id: null });
      // A session is its person's: another person's token may not use it.
      if (s.accountId !== found.body.account_id) return json(res, 403, { error: "forbidden", error_description: "This session belongs to someone else." });
      s.token = bearer; // a refreshed token carries on the same session
      s.seen = Date.now();
      transport = s.transport;
    } else {
      const init = req.method === "POST" && (Array.isArray(body) ? body : [body]).find((m) => m?.method === "initialize");
      if (!init) return json(res, 400, { jsonrpc: "2.0", error: { code: -32000, message: "No session: initialize first" }, id: null });
      const info = init.params?.clientInfo || {};
      const app = [info.title || info.name, info.version].filter(Boolean).join(" ") || "an app";
      transport = await openSession(bearer, found.body.account_id, app);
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
  server.on("close", () => { stopping = true; clearInterval(sweep); if (approver) clearInterval(approver); for (const s of sessions.values()) { release(s); s.transport.close().catch(() => {}); } sessions.clear(); });
  return { server, sessions, tokens, leases, approveAccepted };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const cfg = settings();
  if (!cfg.secret) console.error("[dulybound-mcp] DULYBOUND_MCP_SECRET is not set: every token will be refused");
  const { server } = createApp(cfg, { log: { info: (m) => console.error(m), error: (m) => console.error(m) } });
  server.listen(cfg.port, () => console.error(`dulybound-mcp on :${cfg.port}, serving ${cfg.mcpOrigin} for ${cfg.dulybound}, state in ${cfg.dataDir}`));
}
