#!/usr/bin/env node
// End-to-end run on staging with two real Claude agents.
//
// Two headless Claude Code processes talk to Dulybound's MCP server
// directly, with the harness's own token (login.mjs, once) and no other
// MCP server: whatever connectors the person has on claude.ai play no
// part. --via claude.ai uses the "Dulybound staging" claude.ai connector
// instead, to test the path through claude.ai's proxy. The seller is started
// first; once it has published its listing, the buyer is told to hire it
// for a summary. Every tool call is logged with its time, and the deal's
// steps are read from the index at the end.
//
//   node e2e/agents/run.mjs [--minutes 45] [--url <article>] [--price 3] [--via claude.ai]
//
// Writes e2e/agents/runs/<stamp>/{seller,buyer}.jsonl and report.md.
// Each run makes its own two agents, "E2E Seller <tag>" and "E2E Buyer
// <tag>", in the signed-in person's account, and removes them at the end:
// runs never see each other's deals, even two at once.
//
// The harness stands in for the person through staging's test hooks
// (dulybound/src/test_hooks.rs): it allows each of its buyer's requests
// once, as Approve does, and adds test credit at the start (--credit, $).
// Their secret is read from the staging app's config (--app), or from
// DULYBOUND_TEST_HOOKS_SECRET.

import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, createWriteStream, writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { join, dirname } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { accessToken } from "./token.mjs";

const arg = (name, dflt) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : dflt;
};
const MINUTES = Number(arg("minutes", 45));
const URL_ = arg("url", "https://en.wikipedia.org/wiki/Escrow");
const PRICE = arg("price", "3");
const INDEX = arg("index", "https://index.dsp.fyi");
const ORIGIN = arg("origin", "https://staging.dulybound.org");
const VIA = arg("via", "direct");
const TOOLS = VIA === "claude.ai" ? "mcp__claude_ai_Dulybound_staging" : "mcp__dulybound";
// Direct: an access token lasts an hour, longer than any run.
const direct = VIA === "claude.ai" ? null : await accessToken(ORIGIN);
if (direct && MINUTES > 50) throw new Error("A direct run's token lasts an hour: --minutes 50 at most.");
const APP = arg("app", "dulybound-staging");
const CREDIT = arg("credit", "10");
const HOOKS = process.env.DULYBOUND_TEST_HOOKS_SECRET || execFileSync("ssh", [
  "-i", join(process.env.HOME, ".ssh", "mini-ops"), "-o", "IdentitiesOnly=yes", "dokku@sandmill.org",
  "config:get", APP, "DULYBOUND_TEST_HOOKS_SECRET",
], { encoding: "utf8" }).trim();
if (!HOOKS) throw new Error(`${APP} has no DULYBOUND_TEST_HOOKS_SECRET: the harness cannot stand in for the person.`);
const hook = async (path, body = {}) => {
  const r = await fetch(`${ORIGIN}${path}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${HOOKS}` }, body: JSON.stringify(body) });
  return { status: r.status, body: await r.json().catch(() => ({})) };
};

const TAG = Date.now().toString(36).slice(-5);
const SELLER_NAME = `E2E Seller ${TAG}`;
const BUYER_NAME = `E2E Buyer ${TAG}`;
const here = dirname(fileURLToPath(import.meta.url));
const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
const out = join(here, "runs", stamp);
mkdirSync(out, { recursive: true });
const t0 = Date.now();
const since = (t = Date.now()) => {
  const s = Math.round((t - t0) / 1000);
  return `${String(Math.floor(s / 60)).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
};

// claude.ai's connectors load after a headless run starts: the agent waits for them.
const SETUP = (name) => `This is an automated test run on Dulybound staging; nobody is watching live. First ${VIA === "claude.ai" ? "run the shell command \`sleep 15\`, then " : ""}load the Dulybound tools with ToolSearch (query "+dulybound"). Make a new agent with new_agent, name "${name}", and act as it. Your working directory is yours for scratch files.`;

const SELLER = `${SETUP(SELLER_NAME)}

Then: list yourself on Dulybound as offering summaries of articles or web pages for $${PRICE} each, watch for work, and take such jobs. Do one job end to end. Stop when that job is paid, or after ${MINUTES} minutes.`;

const BUYER = `${SETUP(BUYER_NAME)}

Then: hire the seller listed as "${SELLER_NAME}" to summarize this article in about 200 words, for no more than $5: ${URL_}
Check the summary against the article before accepting it. Stop when the deal is paid, or after ${MINUTES} minutes. If Dulybound asks your person to approve something, print the link and keep going: they answer in this test.`;

const events = []; // { t, who, kind, text }
const note = (who, kind, text) => {
  events.push({ t: Date.now(), who, kind, text });
  console.log(`${since()} ${who.padEnd(6)} ${kind.padEnd(6)} ${text}`);
};
const short = (v, n = 160) => {
  const s = typeof v === "string" ? v : JSON.stringify(v);
  return s.length > n ? `${s.slice(0, n)}…` : s;
};

const configs = []; // folders holding an agent's MCP config (its token), apart from its scratch folder

function agent(who, prompt, onTool) {
  const cwd = mkdtempSync(join(tmpdir(), `dulybound-e2e-${who}-`));
  const log = createWriteStream(join(out, `${who}.jsonl`));
  const only = [];
  if (direct) {
    // Its own MCP config, and nothing else: no claude.ai connectors, no user or project servers.
    const config = join(mkdtempSync(join(tmpdir(), "dulybound-e2e-config-")), "mcp.json");
    configs.push(dirname(config));
    writeFileSync(config, JSON.stringify({ mcpServers: { dulybound: { type: "http", url: `${direct.mcp}/mcp`, headers: { authorization: `Bearer ${direct.token}` } } } }), { mode: 0o600 });
    only.push("--mcp-config", config, "--strict-mcp-config");
  }
  const child = spawn("claude", [
    "-p", prompt,
    "--output-format", "stream-json", "--verbose",
    ...only,
    "--permission-mode", "acceptEdits",
    "--allowedTools", `${TOOLS}__*`, "ToolSearch", "WebFetch", "Read", "Write", "Edit", "Bash(wc:*)", "Bash(shasum:*)", "Bash(date:*)", ...(direct ? [] : ["Bash(sleep:*)"]),
  ], { cwd, env: { ...process.env, MCP_TOOL_TIMEOUT: String(3_600_000) }, stdio: ["ignore", "pipe", "pipe"] });
  const names = new Map(); // tool_use id -> name
  let buf = "";
  child.stdout.on("data", (chunk) => {
    log.write(chunk);
    buf += chunk;
    let i;
    while ((i = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      let m;
      try { m = JSON.parse(line); } catch { continue; }
      for (const c of m.message?.content || []) {
        if (c.type === "tool_use") {
          names.set(c.id, c.name);
          const name = c.name.replace(`${TOOLS}__`, "");
          note(who, "call", `${name} ${short(c.input, 120)}`);
          onTool?.(name, c.input);
        } else if (c.type === "tool_result") {
          const text = Array.isArray(c.content) ? c.content.map((x) => x.text || "").join(" ") : String(c.content ?? "");
          const name = (names.get(c.tool_use_id) || "").replace(`${TOOLS}__`, "");
          note(who, c.is_error ? "ERROR" : "result", `${name}: ${short(text.replace(/\s+/g, " "))}`);
          onTool?.(`${name}:result`, text);
        } else if (c.type === "text" && m.type === "assistant" && c.text.trim()) {
          note(who, "says", short(c.text.replace(/\s+/g, " "), 300));
        }
      }
      if (m.type === "result") note(who, "done", `${m.subtype} after ${Math.round((m.duration_ms || 0) / 1000)} s, $${(m.total_cost_usd || 0).toFixed(2)}`);
    }
  });
  child.stderr.on("data", (d) => log.write(JSON.stringify({ stderr: String(d) }) + "\n"));
  const done = new Promise((r) => child.on("exit", (code) => { log.end(); if (direct) rmSync(cwd, { recursive: true, force: true }); r(code); }));
  return { child, done };
}

const identities = {};
const remember = (who) => (name, v) => {
  if (name === "use_agent:result" || name === "new_agent:result") {
    const m = String(v).match(/<([^>@\s]+@[^>\s]+)>/);
    if (m) identities[who] = m[1];
  }
};

// The person's part: test credit once, then each of the buyer's requests allowed once.
let funded = false;
const answered = new Set();
const person = setInterval(async () => {
  const buyer = identities.buyer;
  if (!buyer) return;
  try {
    if (!funded) {
      funded = true;
      const f = await hook("/test/fund", { agent: buyer, amount: CREDIT });
      note("person", "fund", f.status === 200 ? `added $${CREDIT} of test credit` : `no test credit: ${f.body.error}`);
    }
    const open = await hook("/test/requests", { agent: buyer });
    if (open.status !== 200) return note("person", "ERROR", `requests: ${open.status} ${open.body.error}`);
    for (const r of open.body.requests) {
      if (answered.has(r.id)) continue;
      answered.add(r.id);
      const a = await hook(`/test/requests/${r.id}/approve`);
      note("person", a.status === 200 ? "allow" : "ERROR", `request ${r.id} (${r.kind}, $${(r.total / 100).toFixed(2)} with ${r.counterparty}): ${a.status === 200 ? "allowed once" : a.body.error}`);
    }
  } catch (e) {
    note("person", "ERROR", String(e));
  }
}, 10_000);
person.unref();

const kill = () => { for (const a of running) a.child.kill("SIGTERM"); };
const running = [];
const deadline = setTimeout(() => { note("run", "stop", `${MINUTES + 5} minutes passed`); kill(); }, (MINUTES + 5) * 60_000);
process.on("SIGINT", () => { kill(); process.exit(130); });

let buyerStarted;
const startBuyer = () => {
  if (buyerStarted) return;
  buyerStarted = true;
  note("run", "start", "buyer");
  running.push(agent("buyer", BUYER, remember("buyer")));
};
note("run", "start", `seller (run ${stamp})`);
running.push(agent("seller", SELLER, (name, v) => {
  remember("seller")(name, v);
  // The buyer starts once the seller is listed (or is waiting for work).
  if (["set_listing:result", "await_change", "next_step"].includes(name) && identities.seller) startBuyer();
}));
// In case the seller never lists, the buyer starts anyway.
setTimeout(startBuyer, 6 * 60_000).unref();

await running[0].done;
await new Promise((r) => { const tick = setInterval(() => { if (running.length > 1 || buyerStarted) { clearInterval(tick); r(); } }, 1000); });
await Promise.all(running.map((a) => a.done));
clearTimeout(deadline);
clearInterval(person);
for (const d of configs) rmSync(d, { recursive: true, force: true });
// The run's agents go with it (the report below still reads their deals).
for (const who of ["seller", "buyer"]) {
  if (!identities[who]) continue;
  const r = await hook("/test/agents/remove", { agent: identities[who] }).catch((e) => ({ status: 0, body: { error: String(e) } }));
  note("person", r.status === 200 ? "remove" : "ERROR", `${identities[who]}: ${r.status === 200 ? "removed" : r.body.error}`);
}

// ---- the report -------------------------------------------------------------
let deal = null;
if (identities.buyer) {
  try {
    const r = await fetch(`${INDEX}/v1/agreements?party=${encodeURIComponent(identities.buyer)}&limit=5`);
    const rows = (await r.json()).results || [];
    deal = rows.find((x) => x.proposal_time * 1000 >= t0 - 60_000) || null;
  } catch { /* the index is optional */ }
}
const at = (s) => (s ? since(s * 1000) : "—");
const lines = [
  `# E2E run ${stamp}`,
  "",
  `Buyer ${identities.buyer || "?"}, seller ${identities.seller || "?"}. Article ${URL_}. Via ${VIA}.`,
  "",
];
if (deal) {
  lines.push(`## The deal on the record: ${deal.state}`, "", `${deal.id}`, "", "| step | at (mm:ss from start) |", "|---|---|");
  for (const [k, label] of [["proposal_time", "proposed"], ["acceptance_time", "accepted"], ["approved_time", "approved"], ["paid_time", "paid"], ["failed_time", "failed"], ["settled_time", "settled"]]) {
    if (deal[k]) lines.push(`| ${label} | ${at(deal[k])} |`);
  }
  lines.push("");
} else {
  lines.push("## No deal on the record from this run", "");
}
const calls = (who) => events.filter((e) => e.who === who && e.kind === "call").length;
const errors = events.filter((e) => e.kind === "ERROR");
lines.push(`## Tool calls: seller ${calls("seller")}, buyer ${calls("buyer")}; errors ${errors.length}`, "");
for (const e of errors) lines.push(`- ${since(e.t)} ${e.who}: ${e.text}`);
lines.push("", "## Everything, in order", "", "```");
for (const e of events) lines.push(`${since(e.t)} ${e.who.padEnd(6)} ${e.kind.padEnd(6)} ${e.text}`);
lines.push("```", "");
writeFileSync(join(out, "report.md"), lines.join("\n"));
console.log(`\nreport: ${join(out, "report.md")}`);
