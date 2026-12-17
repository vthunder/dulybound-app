// dulybound-mcp against a fake Dulybound: a token is a person's; a session
// picks one of their agents (or makes one), holds it alone, and keeps each
// agent's state apart. Nothing is served without a live token.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { mkdtempSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { KeyPair } from "@browserid-ng/agent";
import { createApp, settings } from "../server.mjs";

const SECRET = "test-secret-test-secret-test-secret";
const jws = (claims) => `${Buffer.from('{"alg":"none"}').toString("base64url")}.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.sig`;

function handed(id, identity, display) {
  const key = KeyPair.generate();
  return {
    agent_id: id, identity, display, device_key: key.stored,
    credentials: {
      identity, owner: "sam@users.example.com", manager: "manager@example.com", idp: "https://users.example.com",
      access_mint: "https://users.example.com/access/mint",
      device_cert: jws({ typ: "browserid-device-cert-v1", iss: "users.example.com", "public-key": key.publicKey, identities: [identity] }),
      holder: "ag.x", grants: [], kind: "hiring", limits: {}, share_deals: true, refresh: "http://127.0.0.1:9/api/agents/credentials",
    },
  };
}

// Two people: sam (token "sam", "sam-too") with two agents, riya (token "riya") with one.
const PEOPLE = {
  1: [handed(42, "sam+claude@users.example.com", "Sam's Claude"), handed(44, "sam+claude-code@users.example.com", "Sam's Claude Code")],
  2: [handed(43, "riya+claude@users.example.com", "Riya's Claude")],
};
const TOKENS = { sam: 1, "sam-too": 1, riya: 2 };
let fake, app, base, data, accountCalls = 0, made = 0, indexRows = [];
const logged = [];

before(async () => {
  fake = http.createServer(async (req, res) => {
    let raw = ""; for await (const c of req) raw += c;
    const send = (status, body) => { res.writeHead(status, { "content-type": "application/json" }); res.end(JSON.stringify(body)); };
    if (req.url.startsWith("/v1/agreements?")) {
      const party = new URL(req.url, "http://x").searchParams.get("party");
      return send(200, { results: indexRows.filter((r) => r.payer === party || r.payee === party) });
    }
    if (req.headers.authorization !== `Bearer ${SECRET}`) return send(401, { error: "unauthorized" });
    const body = JSON.parse(raw);
    const account = TOKENS[body.token];
    if (!account) return send(401, { error: "invalid_token" });
    const agents = PEOPLE[account];
    if (req.url === "/internal/mcp/account") {
      accountCalls += 1;
      return send(200, { account_id: account, agents: agents.map((a) => ({ id: a.agent_id, identity: a.identity, display: a.display, label: "Claude", paused: false })) });
    }
    if (req.url === "/internal/mcp/agent") {
      const a = agents.find((x) => x.agent_id === body.agent_id);
      return a ? send(200, a) : send(404, { error: "unknown_agent", detail: "no" });
    }
    if (req.url === "/internal/mcp/agents") {
      made += 1;
      const name = body.name || "Claude Code 2";
      const a = handed(100 + made, `sam+${name.toLowerCase().replace(/ /g, "-")}@users.example.com`, body.name || "Sam's Claude Code 2");
      agents.push(a);
      return send(200, a);
    }
    send(404, {});
  });
  await new Promise((r) => fake.listen(0, "127.0.0.1", r));
  data = mkdtempSync(join(tmpdir(), "dulybound-mcp-"));
  const cfg = settings({ DULYBOUND_ORIGIN: `http://127.0.0.1:${fake.address().port}`, DULYBOUND_MCP_SECRET: SECRET, DATA_DIR: data, MCP_ORIGIN: "https://mcp.example", SBO_DAEMON: "http://127.0.0.1:9", AGREEMENTS_RELAY: "http://127.0.0.1:9", AGREEMENTS_INDEX: `http://127.0.0.1:${fake.address().port}`, APPROVE_EVERY_MS: "0" });
  app = createApp(cfg, { log: { error() {}, info: (m) => logged.push(m) } });
  await new Promise((r) => app.server.listen(0, "127.0.0.1", r));
  base = `http://127.0.0.1:${app.server.address().port}`;
});

after(() => { app.server.close(); app.server.closeAllConnections(); fake.close(); fake.closeAllConnections(); });

async function connect(token, name = "t") {
  const transport = new StreamableHTTPClientTransport(new URL(`${base}/`), { requestInit: { headers: { authorization: `Bearer ${token}` } } });
  const c = new Client({ name, version: "0" });
  await c.connect(transport);
  return { c, transport };
}

const call = async (s, name, args = {}) => {
  const r = await s.c.callTool({ name, arguments: args });
  let body; try { body = JSON.parse(r.content[0].text); } catch { body = r.content[0].text; }
  return { error: !!r.isError, body };
};

test("no token: 401 naming where to sign in", async () => {
  const r = await fetch(`${base}/`, { method: "POST", headers: { "content-type": "application/json", accept: "application/json, text/event-stream" }, body: "{}" });
  assert.equal(r.status, 401);
  assert.match(r.headers.get("www-authenticate"), /resource_metadata="https:\/\/mcp\.example\/\.well-known\/oauth-protected-resource"/);
  const meta = await (await fetch(`${base}/.well-known/oauth-protected-resource`)).json();
  assert.deepEqual(meta.authorization_servers, [`http://127.0.0.1:${fake.address().port}`]);
  assert.equal(meta.resource, "https://mcp.example");
  const bad = await fetch(`${base}/`, { method: "POST", headers: { authorization: "Bearer nope", "content-type": "application/json" }, body: "{}" });
  assert.equal(bad.status, 401);
});

test("a session picks an agent first, and each agent keeps its own state", async () => {
  const sam = await connect("sam", "claude-code");
  const riya = await connect("riya");
  try {
    const names = (await sam.c.listTools()).tools.map((t) => t.name);
    for (const n of ["agents", "use_agent", "new_agent", "propose", "list_goals"]) assert.ok(names.includes(n), n);
    assert.ok(!names.includes("connect"));
    const tools = (await sam.c.listTools()).tools;
    assert.equal(tools.find((t) => t.name === "await_change").inputSchema.properties.seconds.maximum, 240);
    assert.equal(tools.find((t) => t.name === "approve").inputSchema.properties.wait_secs.maximum, 240);
    assert.match(sam.c.getInstructions(), /^Before anything else, pick which of your person's agents/);

    // Nothing acts until an agent is picked.
    const early = await call(sam, "list_goals");
    assert.ok(early.error);
    assert.match(early.body, /Pick an agent first/);

    // The person's agents, none in use; another person's are not listed.
    const listed = await call(sam, "agents");
    assert.deepEqual(listed.body.agents.map((a) => a.id), [42, 44]);
    assert.equal(listed.body.agents[0].last_used, "never from an app");
    assert.equal(listed.body.acting_as, null);
    assert.equal((await call(riya, "use_agent", { agent: 42 })).body.error, "unknown_agent");

    // Act as one, by address; its state is its own.
    const picked = await call(sam, "use_agent", { agent: "sam+claude@users.example.com" });
    assert.equal(picked.body.acting_as, "Sam's Claude <sam+claude@users.example.com>");
    await call(riya, "use_agent", { agent: 43 });
    await call(sam, "add_goal", { summary: "Hire a summarizer", kind: "errand" });
    assert.equal((await call(sam, "list_goals")).body.length, 1);
    assert.deepEqual((await call(riya, "list_goals")).body, []);
    const identity = JSON.parse(readFileSync(join(data, "agents", "42", "identity.json"), "utf8"));
    assert.equal(identity.identity, "sam+claude@users.example.com");
    assert.ok(existsSync(join(data, "agents", "42", "terms", "goals.json")));
    assert.ok(!existsSync(join(data, "agents", "43", "terms", "goals.json")));
    assert.equal(JSON.parse(readFileSync(join(data, "agents", "42", "last-used.json"), "utf8")).from, "claude-code 0");

    // Token answers are cached: many calls, no new account calls.
    const before = accountCalls;
    for (let i = 0; i < 5; i++) await call(sam, "list_goals");
    assert.equal(accountCalls, before);

    // Another person's token cannot use this session.
    const r = await fetch(`${base}/`, {
      method: "POST",
      headers: { authorization: "Bearer riya", "mcp-session-id": sam.transport.sessionId, "content-type": "application/json", accept: "application/json, text/event-stream", "mcp-protocol-version": "2025-06-18" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 9, method: "tools/list" }),
    });
    assert.equal(r.status, 403);
  } finally {
    await sam.c.close(); await riya.c.close();
  }
});

test("one session per agent: a second is refused, takes over only when told, and a new agent is its own", async () => {
  const first = await connect("sam", "claude.ai");
  const second = await connect("sam-too", "claude-code");
  try {
    await call(first, "use_agent", { agent: 44 });
    await call(first, "add_goal", { summary: "Write a haiku", kind: "errand" });

    // The other session sees it in use, and is refused it.
    const seen = (await call(second, "agents")).body.agents.find((a) => a.id === 44);
    assert.equal(seen.in_use_by_another_session, true);
    assert.equal(seen.last_used_from, "claude.ai 0");
    const refused = await call(second, "use_agent", { agent: 44 });
    assert.equal(refused.body.error, "in_use");
    assert.match(refused.body.detail, /Sam's Claude Code is in use by another session/);

    // A new agent instead: its own state, nothing of the other's.
    const fresh = await call(second, "new_agent", { name: "Summarizer" });
    assert.equal(fresh.body.acting_as, "Summarizer <sam+summarizer@users.example.com>");
    assert.deepEqual((await call(second, "list_goals")).body, []);

    // Taking over, when told: the first session stops acting as it.
    const taken = await call(second, "use_agent", { agent: 44, take_over: true });
    assert.equal(taken.body.acting_as, "Sam's Claude Code <sam+claude-code@users.example.com>");
    assert.equal((await call(second, "list_goals")).body.length, 1);
    const stopped = await call(first, "list_goals");
    assert.ok(stopped.error);
    assert.match(stopped.body, /Another session took over Sam's Claude Code/);

    // When a session ends, its agent is free again.
    await second.transport.terminateSession();
    await second.c.close();
    await new Promise((r) => setTimeout(r, 50));
    const free = await call(first, "use_agent", { agent: 44 });
    assert.equal(free.error, false, JSON.stringify(free.body));
  } finally {
    await first.c.close();
  }
});

test("the approver approves an agent's accepted deals it pays for, and nothing else", async () => {
  // Agent 42 (sam+claude) has been used; its terms for three deals are here.
  const me = "sam+claude@users.example.com";
  for (const id of ["agr_accepted", "agr_proposed", "agr_approved"]) writeFileSync(join(data, "agents", "42", "terms", `${id}.json`), "{}");
  const row = (id, more) => ({ id, version: 2, state: "accepted", payer: me, payee: "glossa@x.test", proposal_block: 1, ...more });
  indexRows = [
    row("agr_accepted", { acceptance_block: 2 }),
    row("agr_proposed", { state: "proposed" }),
    row("agr_approved", { acceptance_block: 2, approved_block: 3, state: "approved" }),
    row("agr_selling", { acceptance_block: 2, payer: "glossa@x.test", payee: me }),
    row("agr_no_terms", { acceptance_block: 2 }),
  ];
  logged.length = 0;
  await app.approveAccepted();
  const tried = logged.filter((m) => m.includes("approver:")).map((m) => m.match(/agr_[a-z_]+/)?.[0]);
  assert.deepEqual(tried, ["agr_accepted"]);
});

test("a session outlives a restart of the service, agent and all", async () => {
  const sam = await connect("sam", "resumer");
  const picked = await call(sam, "use_agent", { agent: 44, take_over: true });
  assert.equal(picked.error, false, JSON.stringify(picked.body));
  const id = sam.transport.sessionId;
  // A second process on the same data, as after a deploy.
  const cfg = settings({ DULYBOUND_ORIGIN: `http://127.0.0.1:${fake.address().port}`, DULYBOUND_MCP_SECRET: SECRET, DATA_DIR: data, MCP_ORIGIN: "https://mcp.example", SBO_DAEMON: "http://127.0.0.1:9", AGREEMENTS_RELAY: "http://127.0.0.1:9", APPROVE_EVERY_MS: "0" });
  const again = createApp(cfg, { log: { error() {}, info() {} } });
  await new Promise((r) => again.server.listen(0, "127.0.0.1", r));
  // The client carries on with the session it has, without initializing again.
  const ask = (sid, token = "sam") => fetch(`http://127.0.0.1:${again.server.address().port}/`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}`, "mcp-session-id": sid, "content-type": "application/json", accept: "application/json, text/event-stream", "mcp-protocol-version": "2025-06-18" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "agents", arguments: {} } }),
  });
  const answer = async (r) => {
    const text = await r.text();
    const data = text.split("\n").find((l) => l.startsWith("data: "));
    return JSON.parse(data ? data.slice(6) : text);
  };
  try {
    const r = await ask(id);
    assert.equal(r.status, 200);
    const body = JSON.parse((await answer(r)).result.content[0].text);
    assert.equal(body.acting_as, "Sam's Claude Code <sam+claude-code@users.example.com>");
    // Another person's token does not pick it up; nor does a session never seen.
    assert.equal((await ask(id, "riya")).status, 403);
    assert.equal((await ask("00000000-0000-0000-0000-000000000000")).status, 404);
  } finally {
    again.server.close();
    again.server.closeAllConnections();
    await sam.transport.terminateSession().catch(() => {});
  }
});
