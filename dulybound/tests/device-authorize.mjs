// static/device-authorize.js in a pretend browser, no network:
//   node device-authorize.mjs <path to device-authorize.js>
import { readFileSync } from 'node:fs';
import { webcrypto as crypto, createHash } from 'node:crypto';
import vm from 'node:vm';

const source = readFileSync(process.argv[2], 'utf8');
const SITE = 'https://app.test', PAGE = 'https://users.test', BROKER = 'https://broker.example';

// Opens the page with `params`, in a browser signed in at the site as `who`
// (null: nobody). `opener`: the origin of the window that opened it.
async function open(params, who, opener, plant = {}) {
  const seen = { calls: [], messages: [], trips: 0, text: '', link: null, closed: false };
  const store = new Map(Object.entries(plant));
  const codes = new Map(), tickets = new Map();
  const reply = (ok, body) => ({ ok, json: async () => body });
  const fetch = async (url, init) => {
    const body = JSON.parse(init.body);
    seen.calls.push({ url, body });
    if (url === '/device-authorize/ticket') {
      let name = null;
      if (body.presentation) name = body.presentation.split('|')[1];
      else if (codes.has(body.code) && codes.get(body.code).challenge === createHash('sha256').update(body.verifier).digest('base64url')) name = codes.get(body.code).who;
      if (!name) return reply(false, { error: 'Not signed in' });
      tickets.set('t-' + name, name);
      return reply(true, { ticket: 't-' + name, identity: `${name}@users.test` });
    }
    if (url === '/device_cert' && tickets.has(init.headers['x-dulybound-ticket'])) return reply(true, { device_cert: 'D', config_cert: 'C' });
    return reply(false, { error: 'Forbidden' });
  };
  // One load of the page; the site's answer to a trip loads it again.
  const load = async (hash) => {
    let next = null;
    const els = {};
    const attrs = { page: { 'data-site': SITE, 'data-brokers': BROKER } };
    const el = (id) => (els[id] ??= { style: {}, getAttribute: (k) => attrs[id][k], setAttribute(k, v) { if (k === 'href') seen.link = v; }, set textContent(t) { if (id === 'msg') seen.text = t; } });
    const location = { hash, pathname: '/device-authorize', search: '', replace(to) { next = to; } };
    const window = { opener: opener && { postMessage: (m, to) => { if (to === opener) seen.messages.push(m); } }, close() { seen.closed = true; }, addEventListener() {}, removeEventListener() {} };
    vm.runInNewContext(source, {
      window, location, fetch, URL, URLSearchParams, TextEncoder, Uint8Array, btoa, crypto, setTimeout: () => 0, clearTimeout() {},
      document: { getElementById: el }, history: { replaceState() {} },
      sessionStorage: { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v), removeItem: (k) => store.delete(k) },
    });
    await new Promise((r) => setTimeout(r, 30));
    if (next?.startsWith(`${SITE}/device-authorize/from-app?`)) {
      if (++seen.trips > 2) return;
      const challenge = new URL(next).searchParams.get('challenge');
      if (!who) return load('#signed_out=1');
      codes.set('c' + seen.trips, { who, challenge });
      return load('#code=c' + seen.trips);
    }
    seen.gone = next;
  };
  if (typeof params === 'string') codes.set('theirs', { who: 'mallory', challenge: 'the challenge of somebody else, 43 letters..' });
  await load('#' + (typeof params === 'string' ? params : new URLSearchParams(params)));
  return seen;
}

let bad = 0;
const must = (ok, what, seen) => { console.log(ok ? 'ok  ' : 'FAIL', what, ok ? '' : JSON.stringify(seen)); if (!ok) bad++; };
const ask = { device_pubkey: 'k', config_pubkey: 'k', return_origin: BROKER };
const certs = (s) => s.messages.some((m) => m.type === 'browserid:device_certs' && m.device_cert === 'D');

let s = await open({ ...ask, email: 'ada@users.test' }, 'ada', BROKER);
must(certs(s) && s.trips === 1, 'signed in at the site: one trip there, and the broker has the certs', s);
s = await open({ ...ask, email: 'ada@users.test', parent_presentation: 'p|ada' }, null, BROKER);
must(certs(s) && s.trips === 0, "with the window's proof: no trip", s);
s = await open({ ...ask, email: 'ada@users.test' }, null, BROKER);
must(!certs(s) && s.messages[0]?.reason === 'not_signed_in' && s.trips === 1, 'signed out: the window is told, once', s);
s = await open({ ...ask, email: 'ada@users.test', return_url: BROKER + '/resume' }, null, null);
must(s.link?.startsWith(SITE + '/sign-in?next=%2Fdevice-authorize%2Ffrom-app%3Fchallenge%3D'), 'signed out, no pop-up: a link to sign in and come back', s);
s = await open({ ...ask, email: 'ada@users.test', return_url: BROKER + '/resume' }, 'ada', null);
must(s.gone === BROKER + '/resume#device_cert=D&config_cert=C', 'no pop-up: the certs go back in the address', s);
s = await open({ ...ask, email: 'ben@users.test' }, 'ada', BROKER);
must(!certs(s) && s.text.includes('ada@users.test'), "another person's handle: no certs", s);

// app-auth-9: a link somebody else made.
s = await open('code=theirs', 'ada', BROKER, { browserid_device_authorize: JSON.stringify({ ...ask, email: 'ada@users.test' }) });
must(!s.calls.some((c) => c.body.code === 'theirs') && !certs(s), "a stranger's code is not even tried", s);
const evil = { ...ask, return_origin: 'https://evil.example' };
s = await open({ ...evil, email: 'mallory@users.test', parent_presentation: 'p|mallory' }, null, 'https://evil.example');
must(s.calls.length === 0 && s.trips === 0, "a stranger's page signs nobody in", s);
// app-auth-13: any page asks "is this visitor ada?".
for (const email of ['ada@users.test', 'ben@users.test']) {
  s = await open({ ...evil, email }, 'ada', 'https://evil.example');
  must(s.messages.length === 0 && !s.closed && s.trips === 0, `a stranger's page learns nothing (${email})`, s);
}
process.exit(bad ? 1 : 0);
