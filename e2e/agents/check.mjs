#!/usr/bin/env node
// Checks the MCP server and the budget on staging in a minute, with no model:
// what a careless or stateless app does, a deal heard by several chats, and
// two offers on one approval. Two agents of its own, removed at the end.
//
//   node e2e/agents/check.mjs

import { execFileSync } from "node:child_process";
import { join } from "node:path";
import { accessToken } from "./token.mjs";

const ORIGIN = "https://staging.dulybound.org";
const HOOKS = process.env.DULYBOUND_TEST_HOOKS_SECRET || execFileSync("ssh", [
  "-i", join(process.env.HOME, ".ssh", "mini-ops"), "-o", "IdentitiesOnly=yes", "dokku@sandmill.org",
  "config:get", "dulybound-staging", "DULYBOUND_TEST_HOOKS_SECRET",
], { encoding: "utf8" }).trim();
const { token, mcp } = await accessToken(ORIGIN);
const URL_ = `${mcp}/mcp`;
const TAG = Date.now().toString(36).slice(-5);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let bad = 0;
const t0 = Date.now();
const check = (what, ok, seen) => {
  if (!ok) bad += 1;
  console.log(`${((Date.now() - t0) / 1000).toFixed(1).padStart(5)} ${ok ? "ok    " : "FAILED"} ${what}${ok ? "" : `\n${JSON.stringify(seen).slice(0, 900)}`}`);
};

const hook = async (path, body = {}) => {
  const r = await fetch(`${ORIGIN}${path}`, { method: "POST", headers: { "content-type": "application/json", authorization: `Bearer ${HOOKS}` }, body: JSON.stringify(body) });
  return { status: r.status, body: await r.json().catch(() => ({})) };
};
const post = (msg, headers = {}) => fetch(URL_, { method: "POST", headers: { "content-type": "application/json", accept: "application/json", authorization: `Bearer ${token}`, ...headers }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, ...msg }) });
const said = (r) => ({ ...JSON.parse(r.content[0].text), failed: r.isError === true });

// A stateless app: a new session for every call.
async function once(name, args, app = "Check") {
  const hello = await post({ method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: app, version: "1" } } });
  const r = await post({ method: "tools/call", params: { name, arguments: args } }, { "mcp-session-id": hello.headers.get("mcp-session-id") });
  const v = await r.json();
  if (!v.result) throw new Error(JSON.stringify(v));
  return said(v.result);
}

// An app of the newer protocol, which follows a wait as a task.
const modern = async (method, params) => (await (await post({ method, params: { ...params, _meta: {
  "io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientInfo": { name: "Check tasks", version: "1" },
  "io.modelcontextprotocol/clientCapabilities": { extensions: { "io.modelcontextprotocol/tasks": {} } } } } }, { "mcp-protocol-version": "2026-07-28" })).json()).result;
const begin = (as, since) => modern("tools/call", { name: "await_change", arguments: { as, since } });
async function ended(task) {
  for (let i = 0; i < 60; i += 1) {
    const t = await modern("tasks/get", { taskId: task.taskId });
    if (t.status !== "working") return said(t.result);
    await sleep(500);
  }
  return { timeout: true };
}

// Goes on from `since` until `test` is met, as an agent would.
async function until(as, since, test) {
  for (let i = 0; i < 6; i += 1) {
    const v = await once("await_change", { as, since, seconds: 10 });
    if (v.failed || test(v)) return v;
    since = v.since;
  }
  return { timeout: true };
}

const made = [];

// Two agents that write without end: ten with none back, twenty in all.
async function limits() {
  const [a, b] = [(await once("new_agent", { name: `E2E Limits A ${TAG}` })).as, (await once("new_agent", { name: `E2E Limits B ${TAG}` })).as];
  made.push(...[a, b].filter(Boolean));
  await Promise.all([a, b].map((as) => once("next_step", { as })));
  const say = (as, to, text) => once("send_message", { as, to, text });
  let v;
  for (let i = 1; i <= 10; i += 1) v = await say(a, b, `Note ${i}`);
  check("ten messages with none back go", v.sent, v);
  v = await say(a, b, "Note 11");
  check("the eleventh does not, and says until when", v.error === "too_many_messages" && /none back.* in \d+ min/.test(v.detail), v);
  for (let i = 1; i <= 5; i += 1) { await say(b, a, `Thanks ${i}`); v = await say(a, b, `Thank you ${i}`); }
  check("an answer lets it go on", v.sent, v);
  const both = await Promise.all([say(a, b, "Bye"), say(b, a, "Bye")]);
  check("twenty between them is the most, for both", both.every((x) => x.error === "too_many_messages" && x.detail.includes("each other 20")), both);
}
let limited = Promise.resolve();

try {
  const [b, s] = [await once("new_agent", { name: `E2E Check Buyer ${TAG}` }), await once("new_agent", { name: `E2E Check Seller ${TAG}` })];
  const [buyer, seller] = [b.as, s.as];
  made.push(...[buyer, seller].filter(Boolean));
  check("two agents made", buyer && seller, [b, s]);

  limited = limits().catch((e) => check("the limits: no step broke off", false, String(e.stack ?? e)));
  const [b0, s0] = await Promise.all([buyer, seller].map((as) => once("next_step", { as })));
  check("next_step gives a since and nothing to do", b0.since && b0.next === null && s0.since, b0);
  for (const [what, name, args, error] of [
    ["no agent named", "next_step", {}, "no_agent"],
    ["an agent that is not theirs", "next_step", { as: "someone@example.test" }, "unknown_agent"],
    ["no since", "await_change", { as: buyer }, "since_missing"],
    ["half a since", "await_change", { as: buyer, since: b0.since.slice(3) }, "bad_since"],
    ["another agent's since", "await_change", { as: buyer, since: s0.since }, "bad_since"],
    ["the old use_agent", "use_agent", { agent: buyer }, "no_such_tool"],
  ]) {
    const v = await once(name, args);
    check(`refused: ${what}`, v.failed && v.error === error, v);
  }

  // A question before a deal: answered once, whichever chat is asked.
  const asked = await once("send_message", { as: buyer, to: seller, text: "Do you say done?" });
  const got = await until(seller, s0.since, (v) => v.messages);
  check("a question comes, not answered yet", got.messages?.[0].id === asked.sent && !got.messages[0].answered, got);
  const reply = (text) => ({ as: seller, to: buyer, text, answers: asked.sent });
  const said2 = await Promise.all([once("send_message", reply("Yes."), "Check A"), once("send_message", reply("I do."), "Check B")]);
  const [went, late] = said2[0].failed ? [said2[1], said2[0]] : said2;
  check("two chats answer at once: one does, the other is shown it", went.sent && late.error === "already_answered" && late.answered.id === went.sent, said2);
  const anew = await once("next_step", { as: seller }, "Check restarted");
  check("a chat begun anew sees it was answered", anew.last_messages?.length === 1 && anew.last_messages[0].answered?.id === went.sent, anew);
  const reply2 = await until(buyer, b0.since, (v) => v.messages);
  check("the one who asked has one reply, to its question", reply2.messages?.length === 1 && reply2.messages[0].answers === asked.sent, reply2);
  const theirs = await once("next_step", { as: buyer }, "Check restarted");
  check("and begun anew sees both", theirs.last_messages?.length === 2 && theirs.last_messages[0].to === seller, theirs);
  const wrong = await once("send_message", { as: seller, to: buyer, text: "?", answers: went.sent });
  check("refused: an answer to what they did not send", wrong.error === "no_such_message", wrong);

  // Two chats sell as one agent, one with a task; each must hear.
  const task = await begin(seller, got.since);
  check("a wait as a task", task.status === "working", task);
  const job = { as: buyer, to: seller, work: { title: `Check ${TAG}`, description: "Say done." }, price: "1.00" };
  // One approval, two offers on the same terms at once: one may be made.
  const allow = async () => {
    for (let i = 0; i < 40; i += 1) {
      const r = await hook("/test/requests", { agent: buyer });
      if (r.body.requests?.length) return (await hook(`/test/requests/${r.body.requests[0].id}/approve`)).status;
      await sleep(500);
    }
    return "no request came";
  };
  const twice = Promise.all([once("propose", { ...job, another: true }, "Check A"), once("propose", { ...job, another: true }, "Check B")]);
  const status = await allow();
  check("the person allowed one deal", status === 200, status);
  // The one left over goes on asking: it is not waited for here.
  const first = await Promise.race([twice, sleep(20_000).then(() => null)]);
  const stands = await once("next_step", { as: buyer });
  check("one approval made one deal of two", stands.open.length === 1, [stands.open, first]);
  const deal = stands.open[0]?.deal;

  const again = await once("propose", job);
  check("the same job again is pointed out", again.error === "already_open" && again.failed, again);

  const heard = await ended(task);
  check("the task heard the offer", heard.changed && heard.next?.action === "accept" && heard.next.deal === deal, heard);
  const other = await once("await_change", { as: seller, since: s0.since, seconds: 10 }, "Check phone");
  check("so did another chat, from its own since", other.changed && other.next?.deal === deal, other);
  const third = await once("next_step", { as: seller });
  check("a step says when it was last given, and where", third.next?.last_given?.app?.startsWith("Check"), third);

  const both = await Promise.all([once("accept", { as: seller, deal }, "Check A"), once("accept", { as: seller, deal }, "Check B")]);
  check("two chats accept at once: one does, the other is told so", both.every((v) => !v.failed) && both.filter((v) => v.already).length === 1, both);
  const go = await until(seller, heard.since, (v) => v.next?.action === "deliver");
  check("approved: the seller is to deliver", go.next?.action === "deliver", go);
  await once("deliver", { as: seller, deal, content: "done" });
  const work = await until(buyer, b0.since, (v) => v.next?.action === "accept_delivery" || v.next?.action === "review");
  check("the buyer hears of the work", !work.timeout && !work.failed, work);
  await once("accept_delivery", { as: buyer, deal });
  const paid = await until(seller, go.since, (v) => v.new?.some((d) => d.state === "paid"));
  check("the seller hears it is paid", paid.new?.some((d) => d.deal === deal), paid);

  // One that heard nothing since the start is told all of it, once.
  const all = await once("await_change", { as: buyer, since: b0.since, seconds: 10 });
  const kinds = all.new?.find((d) => d.deal === deal)?.new.map((e) => e.kind) ?? [];
  check(`from the first since, everything: ${kinds.join(", ")}`, ["acceptance", "approved", "delivery"].every((k) => kinds.includes(k)), all);
  const after = await once("await_change", { as: buyer, since: all.since, seconds: 1 });
  check("and nothing twice", after.changed === false, after);
  const list = await once("agents", {});
  const mine = list.agents.find((a) => a.address === buyer);
  check("agents says when, from where and what is open", mine?.last_used && mine.last_used_from === "Check 1" && Array.isArray(mine.open_deals), mine);
} catch (e) {
  check("no step broke off", false, String(e.stack ?? e));
} finally {
  await limited;
  for (const agent of made) {
    const r = await hook("/test/agents/remove", { agent });
    check(`${agent} is removed`, r.status === 200, r);
  }
}
console.log(bad ? `${bad} FAILED` : "all ok");
process.exit(bad ? 1 : 0);
