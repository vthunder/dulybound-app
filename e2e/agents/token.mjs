// The e2e harness's own token for a Dulybound environment, kept out of the
// repo in ~/.config/dulybound-e2e/<host>.json, readable only by you.

import { readFileSync, writeFileSync, mkdirSync, chmodSync, existsSync } from "node:fs";
import { join } from "node:path";
import { homedir } from "node:os";

const DIR = join(homedir(), ".config", "dulybound-e2e");

export const tokenFile = (origin) => join(DIR, `${new URL(origin).host}.json`);

export function saveToken(origin, kept) {
  mkdirSync(DIR, { recursive: true, mode: 0o700 });
  const file = tokenFile(origin);
  writeFileSync(file, JSON.stringify(kept, null, 2) + "\n", { mode: 0o600 });
  chmodSync(file, 0o600);
}

/** A fresh access token (an hour), renewing the kept refresh token. */
export async function accessToken(origin) {
  const file = tokenFile(origin);
  if (!existsSync(file)) throw new Error(`No token for ${origin}: run node e2e/agents/login.mjs once.`);
  const kept = JSON.parse(readFileSync(file, "utf8"));
  const r = await fetch(`${kept.origin}/oauth/token`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: kept.refresh_token, client_id: kept.client_id }),
  });
  if (!r.ok) throw new Error(`The kept token was refused (${r.status}): run node e2e/agents/login.mjs again.`);
  const t = await r.json();
  // The old refresh token is spent: keep the new one before anything else.
  saveToken(origin, { ...kept, refresh_token: t.refresh_token });
  return { token: t.access_token, mcp: kept.mcp };
}
