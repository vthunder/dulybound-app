// dulybound-mcp against a fake Dulybound: tokens become agents, each agent
// keeps its own state, and nothing is served without a live token.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { mkdtempSync, existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { KeyPair } from "@browserid-ng/agent";
import { createApp, settings } from "../server.mjs";

const SECRET = "test-secret-test-secret-test-secret";
const jws = (claims) => `${Buffer.from('{"alg":"none"}').toString("base64url")}.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.sig`;

function handed(id, identity) {
  const key = KeyPair.generate();
  return {
    agent_id: id, identity, display: "Sam's Claude", device_key: key.stored,
    credentials: {
      identity, owner: "sam@users.example.com", manager: "manager@example.com", idp: "https://users.example.com",
      access_mint: "https://users.example.com/access/mint",
      device_cert: jws({ typ: "browserid-device-cert-v1", iss: "users.example.com", "public-key": key.publicKey, identities: [identity] }),
      holder: "ag.x", grants: [], kind: "hiring", limits: {}, share_deals: true, refresh: "http://127.0.0.1:9/api/agents/credentials",
    },
  };
}

const AGENTS = { good: handed(42, "sam+claude@users.example.com"), other: handed(43, "riya+claude@users.example.com") };
let fake, app, base, data, internalCalls = 0;

before(async () => {
  fake = http.createServer(async (req, res) => {
    let raw = ""; for await (const c of req) raw += c;
    internalCalls += 1;
    if (req.headers.authorization !== `Bearer ${SECRET}`) { res.writeHead(401); return res.end("{}"); }
    const found = AGENTS[JSON.parse(raw).token];
    res.writeHead(found ? 200 : 401, { "content-type": "application/json" });
    res.end(JSON.stringify(found || { error: "invalid_token" }));
  });
  await new Promise((r) => fake.listen(0, "127.0.0.1", r));
  data = mkdtempSync(join(tmpdir(), "dulybound-mcp-"));
  const cfg = settings({ DULYBOUND_ORIGIN: `http://127.0.0.1:${fake.address().port}`, DULYBOUND_MCP_SECRET: SECRET, DATA_DIR: data, MCP_ORIGIN: "https://mcp.example", SBO_DAEMON: "http://127.0.0.1:9", AGREEMENTS_RELAY: "http://127.0.0.1:9" });
  app = createApp(cfg, { log: { error() {} } });
  await new Promise((r) => app.server.listen(0, "127.0.0.1", r));
  base = `http://127.0.0.1:${app.server.address().port}`;
});

after(() => { app.server.close(); fake.close(); });

async function connect(token) {
  const transport = new StreamableHTTPClientTransport(new URL(`${base}/`), { requestInit: { headers: { authorization: `Bearer ${token}` } } });
  const c = new Client({ name: "t", version: "0" });
  await c.connect(transport);
  return { c, transport };
}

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

test("a token's agent gets the hosted tools and its own state", async () => {
  const sam = await connect("good");
  const riya = await connect("other");
  try {
    const names = (await sam.c.listTools()).tools.map((t) => t.name);
    assert.ok(!names.includes("connect"));
    assert.ok(names.includes("propose"));
    assert.match(sam.c.getInstructions(), /Dulybound runs you/);
    await sam.c.callTool({ name: "add_goal", arguments: { summary: "Hire a summarizer", kind: "errand" } });
    assert.equal(JSON.parse((await sam.c.callTool({ name: "list_goals", arguments: {} })).content[0].text).length, 1);
    assert.deepEqual(JSON.parse((await riya.c.callTool({ name: "list_goals", arguments: {} })).content[0].text), []);
    const identity = JSON.parse(readFileSync(join(data, "agents", "42", "identity.json"), "utf8"));
    assert.equal(identity.identity, "sam+claude@users.example.com");
    assert.equal(identity.credential.device_key, AGENTS.good.device_key);
    assert.ok(existsSync(join(data, "agents", "42", "terms", "goals.json")));
    assert.ok(!existsSync(join(data, "agents", "43", "terms", "goals.json")));

    // Answers are cached: many calls, few internal calls.
    const before = internalCalls;
    for (let i = 0; i < 5; i++) await sam.c.callTool({ name: "list_goals", arguments: {} });
    assert.equal(internalCalls, before);

    // Another agent's token cannot use this session.
    const r = await fetch(`${base}/`, {
      method: "POST",
      headers: { authorization: "Bearer other", "mcp-session-id": sam.transport.sessionId, "content-type": "application/json", accept: "application/json, text/event-stream", "mcp-protocol-version": "2025-06-18" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 9, method: "tools/list" }),
    });
    assert.equal(r.status, 403);
  } finally {
    await sam.c.close(); await riya.c.close();
  }
});
