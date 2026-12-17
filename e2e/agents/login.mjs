#!/usr/bin/env node
// Once: lets the e2e harness act for a person on Dulybound staging.
//
// Registers an OAuth client named "Dulybound e2e", opens the sign-in page
// for it, and keeps the refresh token in ~/.config/dulybound-e2e/<env>.json
// (only you can read it). run.mjs swaps that refresh token for a fresh pair
// on every run, so it stays good while runs keep happening (90 days each).
//
//   node e2e/agents/login.mjs [--origin https://staging.dulybound.org]
//
// Sign in as the person whose agents the runs use, then press Allow.

import { createServer } from "node:http";
import { createHash, randomBytes } from "node:crypto";
import { spawn } from "node:child_process";
import { saveToken, tokenFile } from "./token.mjs";

const arg = (name, dflt) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : dflt;
};
const ORIGIN = arg("origin", "https://staging.dulybound.org");
const MCP = arg("mcp", "https://mcp-staging.dulybound.org");

const b64 = (b) => b.toString("base64url");
const verifier = b64(randomBytes(32));
const challenge = b64(createHash("sha256").update(verifier).digest());
const state = b64(randomBytes(16));

const server = createServer();
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const redirect = `http://127.0.0.1:${server.address().port}/callback`;

const reg = await fetch(`${ORIGIN}/oauth/register`, {
  method: "POST",
  headers: { "content-type": "application/json" },
  body: JSON.stringify({ client_name: "Dulybound e2e", redirect_uris: [redirect], token_endpoint_auth_method: "none", grant_types: ["authorization_code", "refresh_token"] }),
});
if (!reg.ok) throw new Error(`register: ${reg.status} ${await reg.text()}`);
const { client_id } = await reg.json();

const url = new URL(`${ORIGIN}/oauth/authorize`);
for (const [k, v] of Object.entries({ response_type: "code", client_id, redirect_uri: redirect, code_challenge: challenge, code_challenge_method: "S256", state, resource: MCP })) url.searchParams.set(k, v);
console.log(`Sign in and press Allow:\n\n  ${url}\n`);
if (process.platform === "darwin" && !process.argv.includes("--no-open")) spawn("open", [url.href], { stdio: "ignore" });

const code = await new Promise((resolve, reject) => {
  server.on("request", (req, res) => {
    const q = new URL(req.url, redirect).searchParams;
    if (!req.url.startsWith("/callback")) { res.writeHead(404).end(); return; }
    res.writeHead(200, { "content-type": "text/plain" });
    if (q.get("state") !== state) { res.end("State did not match; run login again."); return reject(new Error("state mismatch")); }
    if (q.get("error")) { res.end(`Not allowed: ${q.get("error")}`); return reject(new Error(q.get("error"))); }
    res.end("Done: you can close this tab.");
    resolve(q.get("code"));
  });
});
server.close();

const tok = await fetch(`${ORIGIN}/oauth/token`, {
  method: "POST",
  headers: { "content-type": "application/x-www-form-urlencoded" },
  body: new URLSearchParams({ grant_type: "authorization_code", code, code_verifier: verifier, client_id, redirect_uri: redirect }),
});
if (!tok.ok) throw new Error(`token: ${tok.status} ${await tok.text()}`);
const t = await tok.json();
saveToken(ORIGIN, { origin: ORIGIN, mcp: MCP, client_id, refresh_token: t.refresh_token });
console.log(`Kept in ${tokenFile(ORIGIN)}. Runs need nobody from here on.`);
