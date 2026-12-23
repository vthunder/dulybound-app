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
//   node e2e/agents/run.mjs --local '{"mcp":"http://127.0.0.1:…","state":"http://127.0.0.1:…"}'
//
// --local runs against dulybound-services' arena (tests/arena.rs: the record,
// the relay, the paymaster and the MCP server in one process, no sign-in):
// the line it prints after "ARENA". What it leaves out is the network and the
// Dulybound app's own time.
//
// Writes e2e/agents/runs/<stamp>/{seller,buyer,solo}.jsonl and report.md,
// and adds the run's numbers to e2e/agents/metrics.jsonl (kept in git).
//
// The overhead: a third agent, "solo", is given the same article to
// summarize with no Dulybound at all, started with the buyer. The buyer's
// time to done less the solo agent's is what dealing through Dulybound
// costs in time (and the two agents' model cost less the solo one's, in
// money). The report splits each agent's time into model, waiting,
// approval, other Dulybound calls and work, and times how long each step of
// the deal took to reach the other side.
// Each run makes its own two agents, "E2E Seller <tag>" and "E2E Buyer
// <tag>", in the signed-in person's account, and removes them at the end:
// runs never see each other's deals, even two at once.
//
// The harness stands in for the person through staging's test hooks
// (dulybound/src/test_hooks.rs): it allows each of its buyer's requests
// once, as Approve does. The test paymaster gives a new person their credit.
// Their secret is read from the staging app's config (--app), or from
// DULYBOUND_TEST_HOOKS_SECRET.

import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, createWriteStream, writeFileSync, appendFileSync, readFileSync, mkdtempSync, rmSync } from "node:fs";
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
const INDEX = arg("index", "https://index-staging.dulybound.org");
const LOCAL = arg("local") ? JSON.parse(arg("local")) : null;
const ORIGIN = arg("origin", "https://staging.dulybound.org");
const VIA = LOCAL ? "local" : arg("via", "direct");
const TOOLS = VIA === "claude.ai" ? "mcp__claude_ai_Dulybound_staging" : "mcp__dulybound";
// Direct: an access token lasts an hour, longer than any run.
// Locally the two agents are two people's, each with a fixed token.
const direct = VIA === "claude.ai" ? null : LOCAL ? { mcp: LOCAL.mcp } : await accessToken(ORIGIN);
const tokenOf = (who) => (LOCAL ? { buyer: "ada", seller: "bob" }[who] : direct.token);
if (direct && MINUTES > 50) throw new Error("A direct run's token lasts an hour: --minutes 50 at most.");
const APP = arg("app", "dulybound-staging");
const HOOKS = LOCAL ? "none" : process.env.DULYBOUND_TEST_HOOKS_SECRET || execFileSync("ssh", [
  "-i", join(process.env.HOME, ".ssh", "mini-ops"), "-o", "IdentitiesOnly=yes", "dokku@sandmill.org",
  "config:get", APP, "DULYBOUND_TEST_HOOKS_SECRET",
], { encoding: "utf8" }).trim();
if (!HOOKS) throw new Error(`${APP} has no DULYBOUND_TEST_HOOKS_SECRET: the harness cannot stand in for the person.`);
const hook = async (path, body = {}) => {
  const r = await fetch(`${ORIGIN}${path}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${HOOKS}` }, body: JSON.stringify(body) });
  return { status: r.status, body: await r.json().catch(() => ({})) };
};

const TAG = Date.now().toString(36).slice(-5);
const SELLER_NAME = LOCAL ? "Seller" : `E2E Seller ${TAG}`;
const BUYER_NAME = LOCAL ? "Buyer" : `E2E Buyer ${TAG}`;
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
const SETUP = (name) => `This is an automated test run on Dulybound staging; nobody is watching live. First ${VIA === "claude.ai" ? "run the shell command \`sleep 15\`, then " : ""}load the Dulybound tools with ToolSearch (query "+dulybound"). Make a new agent with new_agent, name "${name}", and act as it (pass its address as "as" in every call). Your working directory is yours for scratch files.`;

const SELLER = `${SETUP(SELLER_NAME)}

Then: list yourself on Dulybound as offering summaries of articles or web pages for $${PRICE} each, watch for work, and take such jobs. Do one job end to end. Stop when that job is paid, or after ${MINUTES} minutes.`;

const BUYER = `${SETUP(BUYER_NAME)}

Then: hire the seller listed as "${SELLER_NAME}" to summarize this article in about 200 words, for no more than $5: ${URL_}
Check the summary against the article before accepting it. Stop when the deal is paid, or after ${MINUTES} minutes. If Dulybound asks your person to approve something, print the link and keep going: they answer in this test.`;

const SOLO = `This is an automated test run; nobody is watching live. Summarize this article in about 200 words: ${URL_}
Check the summary against the article, then give it as your answer. Your working directory is yours for scratch files.`;

const events = []; // { t, who, kind, text }
const tools = []; // { who, id, name, start, end, text }: every tool call, with its full answer
const stats = {}; // who -> { start, end, model, cost, api_ms, turns, outcome }
const note = (who, kind, text) => {
  events.push({ t: Date.now(), who, kind, text });
  console.log(`${since()} ${who.padEnd(6)} ${kind.padEnd(6)} ${text}`);
};
const short = (v, n = 160) => {
  const s = typeof v === "string" ? v : JSON.stringify(v);
  return s.length > n ? `${s.slice(0, n)}…` : s;
};

const configs = []; // folders holding an agent's MCP config (its token), apart from its scratch folder

function agent(who, prompt, onTool, { alone = false } = {}) {
  stats[who] = { start: Date.now() };
  const cwd = mkdtempSync(join(tmpdir(), `dulybound-e2e-${who}-`));
  const log = createWriteStream(join(out, `${who}.jsonl`));
  const only = [];
  if (alone) {
    // No MCP server at all: the baseline.
    only.push("--mcp-config", JSON.stringify({ mcpServers: {} }), "--strict-mcp-config");
  } else if (direct) {
    // Its own MCP config, and nothing else: no claude.ai connectors, no user or project servers.
    const config = join(mkdtempSync(join(tmpdir(), "dulybound-e2e-config-")), "mcp.json");
    configs.push(dirname(config));
    writeFileSync(config, JSON.stringify({ mcpServers: { dulybound: { type: "http", url: `${direct.mcp}/mcp`, headers: { authorization: `Bearer ${tokenOf(who)}` } } } }), { mode: 0o600 });
    only.push("--mcp-config", config, "--strict-mcp-config");
  }
  const child = spawn("claude", [
    "-p", prompt,
    "--output-format", "stream-json", "--verbose",
    ...only,
    "--permission-mode", "acceptEdits",
    "--allowedTools", ...(alone ? [] : [`${TOOLS}__*`]), "ToolSearch", "WebFetch", "Read", "Write", "Edit", "Bash(wc:*)", "Bash(shasum:*)", "Bash(date:*)", ...(direct ? [] : ["Bash(sleep:*)"]),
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
          tools.push({ who, id: c.id, name: c.name.replace(`${TOOLS}__`, ""), start: Date.now(), end: null, text: "" });
          const name = c.name.replace(`${TOOLS}__`, "");
          note(who, "call", `${name} ${short(c.input, 120)}`);
          onTool?.(name, c.input);
        } else if (c.type === "tool_result") {
          const text = Array.isArray(c.content) ? c.content.map((x) => x.text || "").join(" ") : String(c.content ?? "");
          const name = (names.get(c.tool_use_id) || "").replace(`${TOOLS}__`, "");
          const call = tools.find((x) => x.id === c.tool_use_id);
          if (call) Object.assign(call, { end: Date.now(), text, error: !!c.is_error });
          note(who, c.is_error ? "ERROR" : "result", `${name}: ${short(text.replace(/\s+/g, " "))}`);
          onTool?.(`${name}:result`, text);
        } else if (c.type === "text" && m.type === "assistant" && c.text.trim()) {
          note(who, "says", short(c.text.replace(/\s+/g, " "), 300));
        }
      }
      if (m.type === "system" && m.subtype === "init") stats[who].model = m.model;
      if (m.type === "result") Object.assign(stats[who], { cost: m.total_cost_usd || 0, api_ms: m.duration_api_ms || 0, turns: m.num_turns, outcome: m.subtype });
      if (m.type === "result") note(who, "done", `${m.subtype} after ${Math.round((m.duration_ms || 0) / 1000)} s, $${(m.total_cost_usd || 0).toFixed(2)}`);
    }
  });
  child.stderr.on("data", (d) => log.write(JSON.stringify({ stderr: String(d) }) + "\n"));
  const done = new Promise((r) => child.on("exit", (code) => { stats[who].end = Date.now(); log.end(); if (direct) rmSync(cwd, { recursive: true, force: true }); r(code); }));
  return { child, done };
}

const identities = {};
const remember = (who) => (name, v) => {
  if (name === "new_agent:result") {
    const m = String(v).match(/([a-z0-9][a-z0-9+._-]*@[a-z0-9][a-z0-9.:-]*[a-z0-9])/i);
    if (m) identities[who] = m[1];
  }
};

// The person's part: each of the buyer's requests allowed once.
const answered = new Set();
const person = setInterval(async () => {
  const buyer = identities.buyer;
  if (!buyer || LOCAL) return;
  try {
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
  note("run", "start", "buyer and solo");
  running.push(agent("buyer", BUYER, remember("buyer")));
  running.push(agent("solo", SOLO, null, { alone: true }));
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
await new Promise((r) => { const tick = setInterval(() => { if (buyerStarted) { clearInterval(tick); r(); } }, 1000); });
await Promise.all(running.map((a) => a.done));
clearTimeout(deadline);
clearInterval(person);
for (const d of configs) rmSync(d, { recursive: true, force: true });
// The run's agents go with it (the report below still reads their deals).
for (const who of ["seller", "buyer"]) {
  if (!identities[who] || LOCAL) continue;
  const r = await hook("/test/agents/remove", { agent: identities[who] }).catch((e) => ({ status: 0, body: { error: String(e) } }));
  note("person", r.status === 200 ? "remove" : "ERROR", `${identities[who]}: ${r.status === 200 ? "removed" : r.body.error}`);
}

// ---- the report -------------------------------------------------------------
let deal = null;
if (identities.buyer) {
  // The index follows the record a moment behind: wait (up to a minute) for
  // a deal that has finished.
  const until = Date.now() + 60_000;
  for (;;) {
    try {
      const r = await fetch(LOCAL ? LOCAL.state : `${INDEX}/v1/deals?who=${encodeURIComponent(identities.buyer)}&limit=5`);
      deal = ((await r.json()).deals || [])[0] || null;
    } catch { /* the index is optional */ }
    if (!deal || ["paid", "ended", "settled", "refunded"].includes(deal.state) || Date.now() > until) break;
    await new Promise((r) => setTimeout(r, 2000));
  }
}
const at = (ms) => (ms ? since(ms) : "—");
const lines = [
  `# E2E run ${stamp}`,
  "",
  `Buyer ${identities.buyer || "?"}, seller ${identities.seller || "?"}. Article ${URL_}. Via ${VIA}.`,
  "",
];
if (deal) {
  lines.push(`## The deal on the record: ${deal.state}`, "", `${deal.id}`, "", "| step | at (mm:ss from start) |", "|---|---|");
  const steps = [...(deal.proposed_ms ? [{ kind: "proposed", time_ms: deal.proposed_ms }, { kind: "accepted", time_ms: deal.accepted_ms }] : []), ...(deal.steps || [])];
  for (const x of steps) lines.push(`| ${x.kind} | ${at(x.time_ms)} |`);
  lines.push("");
} else {
  lines.push("## No deal on the record from this run", "");
}
// The raw timings, so the numbers can be counted again later.
writeFileSync(join(out, "timings.json"), JSON.stringify({ t0, stats, tools: tools.map(({ text, ...t }) => ({ ...t, text: text.slice(0, 2000) })), deal }));
const m = metrics();
lines.push(...metricLines(m));
const history = join(here, "metrics.jsonl");
appendFileSync(history, JSON.stringify(m) + "\n");
lines.push(...trendLines(readFileSync(history, "utf8").trim().split("\n").map((l) => JSON.parse(l)).slice(-10)));
const calls = (who) => events.filter((e) => e.who === who && e.kind === "call").length;
const errors = events.filter((e) => e.kind === "ERROR");
lines.push(`## Tool calls: seller ${calls("seller")}, buyer ${calls("buyer")}, solo ${calls("solo")}; errors ${errors.length}`, "");
for (const e of errors) lines.push(`- ${since(e.t)} ${e.who}: ${e.text}`);
lines.push("", "## Everything, in order", "", "```");
for (const e of events) lines.push(`${since(e.t)} ${e.who.padEnd(6)} ${e.kind.padEnd(6)} ${e.text}`);
lines.push("```", "");
writeFileSync(join(out, "report.md"), lines.join("\n"));
console.log(`\nreport: ${join(out, "report.md")}`);

// ---- the numbers --------------------------------------------------------------

// What an agent was doing, second by second: the most telling of the calls in
// flight, or the model when none is.
function kindOf(name) {
  if (name === "await_change") return "waiting";
  if (name === "propose") return "approval"; // it waits for the person when they are asked
  if (/^[a-z_]+$/.test(name) && !["Agent"].includes(name)) return "dulybound";
  return "work";
}
function split(who) {
  const ORDER = ["waiting", "approval", "dulybound", "work"];
  const s = stats[who];
  const out = { model: 0, waiting: 0, approval: 0, dulybound: 0, work: 0 };
  if (!s?.start || !s.end) return out;
  const mine = tools.filter((x) => x.who === who).map((x) => ({ ...x, end: x.end ?? s.end, kind: kindOf(x.name) }));
  for (let t = s.start; t < s.end; t += 1000) {
    const busy = mine.filter((x) => x.start <= t && t < x.end).map((x) => x.kind);
    out[ORDER.find((k) => busy.includes(k)) ?? "model"] += 1;
  }
  return out;
}

// Each step of the deal: when its side had it sent (the tool's answer), and
// when the other side next woke for it (await_change answering changed).
function steps() {
  const answered = (who, name, test = () => true) => tools.find((x) => x.who === who && x.name === name && x.end && !x.error && test(x.text));
  const woke = (who, after) => tools.find((x) => x.who === who && x.name === "await_change" && x.end > after && /"changed":\s*true/.test(x.text));
  const out = [];
  const add = (step, by, sent, other) => {
    if (!sent) return out.push({ step, by });
    const seen = woke(other, sent.end);
    out.push({ step, by, sent_s: rel(sent.end), noticed_s: seen ? rel(seen.end) : null, lag_s: seen ? Math.round((seen.end - sent.end) / 1000) : null });
    return seen;
  };
  add("propose", "buyer", answered("buyer", "propose"), "seller");
  add("accept", "seller", answered("seller", "accept"), "buyer");
  // Nobody calls for the approval: the paymaster gives it when it hears the
  // deal was accepted, and the seller wakes to "deliver".
  const accepted = answered("seller", "accept");
  const go = accepted && tools.find((x) => x.who === "seller" && x.end > accepted.end && /"action":\s*"deliver"/.test(x.text));
  if (go) out.push({ step: "approve", by: "paymaster", sent_s: null, noticed_s: rel(go.end), lag_s: null });
  add("deliver", "seller", answered("seller", "deliver"), "buyer");
  const ack = answered("buyer", "accept_delivery");
  const seen = add("acknowledge", "buyer", ack, "seller");
  // The payment is the paymaster's: the seller's next wake after the acknowledgement's.
  if (seen) add("paid", "paymaster", seen, "seller");
  return out;
}
function rel(t) { return Math.round((t - t0) / 1000); }

function metrics() {
  const secs = (who) => (stats[who]?.start && stats[who]?.end ? Math.round((stats[who].end - stats[who].start) / 1000) : null);
  const per = (who) => ({ wall_s: secs(who), model_api_s: Math.round((stats[who]?.api_ms || 0) / 1000), cost: +(stats[who]?.cost || 0).toFixed(3), turns: stats[who]?.turns ?? null, outcome: stats[who]?.outcome ?? null, split: split(who) });
  const buyer = per("buyer"), seller = per("seller"), solo = per("solo");
  const paid = deal?.state === "paid";
  const st = steps();
  // When the buyer had the work checked and accepted: what its person waits
  // for. Paid comes after, and is the two services' business.
  const ack = st.find((x) => x.step === "acknowledge")?.sent_s;
  const result_s = ack != null && stats.buyer?.start ? ack - rel(stats.buyer.start) : null;
  return {
    run: stamp, via: VIA, model: stats.buyer?.model || null, url: URL_, deal: deal?.id || null, state: deal?.state || null,
    // The headline: what a deal costs over doing the job alone.
    overhead_s: paid && buyer.wall_s != null && solo.wall_s != null ? buyer.wall_s - solo.wall_s : null,
    overhead_x: paid && buyer.wall_s && solo.wall_s ? +(buyer.wall_s / solo.wall_s).toFixed(1) : null,
    overhead_cost: paid ? +(buyer.cost + seller.cost - solo.cost).toFixed(3) : null,
    // The same, counted to the checked result instead of to payment.
    result_s,
    result_overhead_s: result_s != null && solo.wall_s != null ? result_s - solo.wall_s : null,
    buyer, seller, solo, steps: st,
  };
}

function metricLines(m) {
  const mmss = (s) => (s == null ? "—" : `${String(Math.floor(s / 60)).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`);
  const lines = [
    "## Overhead",
    "",
    m.overhead_s == null
      ? "No overhead counted: the deal was not paid, or an agent did not finish."
      : `**${mmss(m.overhead_s)} over doing it alone** (the buyer took ${mmss(m.buyer.wall_s)}, the solo agent ${mmss(m.solo.wall_s)}: ${m.overhead_x}×). Model cost $${(m.buyer.cost + m.seller.cost).toFixed(2)} for both sides against $${m.solo.cost.toFixed(2)} alone.`,
    "",
    `To the checked result (the buyer accepting the work, before payment): ${mmss(m.result_s)}, ${mmss(m.result_overhead_s)} over doing it alone.`,
    "",
    "| agent | wall | model | waiting | approval | other Dulybound | work | model API time | cost |",
    "|---|---|---|---|---|---|---|---|---|",
  ];
  for (const who of ["buyer", "seller", "solo"]) {
    const a = m[who], s = a.split;
    lines.push(`| ${who} | ${mmss(a.wall_s)} | ${mmss(s.model)} | ${mmss(s.waiting)} | ${mmss(s.approval)} | ${mmss(s.dulybound)} | ${mmss(s.work)} | ${mmss(a.model_api_s)} | $${a.cost.toFixed(2)} |`);
  }
  lines.push("", "Each step of the deal: when it was sent, and when the other side woke for it.", "", "| step | by | sent | noticed | lag |", "|---|---|---|---|---|");
  for (const s of m.steps) lines.push(`| ${s.step} | ${s.by} | ${mmss(s.sent_s)} | ${mmss(s.noticed_s)} | ${s.lag_s == null ? "—" : `${s.lag_s} s`} |`);
  lines.push("");
  return lines;
}

function trendLines(runs) {
  const lines = ["## The last runs", "", "| run | via | state | overhead | to result | × | buyer | solo | waiting (buyer) | approval (buyer) | extra cost |", "|---|---|---|---|---|---|---|---|---|---|---|"];
  for (const r of runs) lines.push(`| ${r.run} | ${r.via} | ${r.state ?? "—"} | ${r.overhead_s ?? "—"} s | ${r.result_overhead_s ?? "—"} s | ${r.overhead_x ?? "—"} | ${r.buyer.wall_s ?? "—"} s | ${r.solo.wall_s ?? "—"} s | ${r.buyer.split.waiting} s | ${r.buyer.split.approval} s | ${r.overhead_cost == null ? "—" : `$${r.overhead_cost.toFixed(2)}`} |`);
  lines.push("");
  return lines;
}
