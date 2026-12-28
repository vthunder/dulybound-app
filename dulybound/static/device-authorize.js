// The identity provider's page for handle@<handle domain> (the device-cert
// model). The broker's sign-in window opens it with
//   #email=…&device_pubkey=…&config_pubkey=…&return_origin=…
// It gets this browser's two certs for the person's handle from POST
// /device_cert, and hands them back to the window that opened it: one of the
// brokers' (data-brokers), and no other.
//
// Who the person is, it learns with a ticket (src/tickets.rs): for the proof
// the sign-in window passes along, or by a trip to the site, whose session is
// its own. Nothing here signs the browser in.
(function () {
  'use strict';
  var KEY = 'browserid_device_authorize';
  var VERIFIER = 'dulybound_device_verifier';
  var page = document.getElementById('page');
  var site = page.getAttribute('data-site');
  var brokers = page.getAttribute('data-brokers').split(' ');
  var msg = document.getElementById('msg');
  var act = document.getElementById('act');
  var actLink = document.getElementById('act-link');

  function say(text) { msg.textContent = text; }
  // Stop with a message, and optionally one link to follow.
  function fail(text, link) {
    msg.className = '';
    msg.textContent = text;
    if (link) {
      actLink.textContent = link.text;
      actLink.setAttribute('href', link.href);
      act.style.display = '';
    }
  }

  // Keep the fragment's parameters. sessionStorage survives the trip to the
  // site and back; the fragment itself never reaches the server.
  var frag = location.hash.length > 1 ? location.hash.slice(1) : '';
  var fromSite = null;
  if (frag) {
    var p = new URLSearchParams(frag);
    if (p.get('code') || p.get('signed_out')) fromSite = { code: p.get('code') };
    if (p.get('agent_email')) {
      history.replaceState(null, '', location.pathname + location.search);
      return fail('Dulybound does not issue identities for agents this way yet.');
    }
    if (p.get('email') && p.get('device_pubkey') && p.get('config_pubkey') && p.get('return_origin')) {
      try {
        sessionStorage.setItem(KEY, JSON.stringify({
          email: p.get('email'),
          device_pubkey: p.get('device_pubkey'),
          config_pubkey: p.get('config_pubkey'),
          // The broker's stable holder for this browser: passed through to /device_cert.
          holder: p.get('holder') || null,
          // Hold mode: stay open after posting the certs, so the sign-in
          // window can ask for one re-issue under another holder.
          hold: p.get('hold') || null,
          // A presentation of the person's own address, for this origin, made
          // by the sign-in window: it says who the person is.
          parent_presentation: p.get('parent_presentation') || null,
          return_origin: p.get('return_origin'),
          // Redirect mode (browsers that block popups): go back to this URL
          // instead of posting a message to an opener.
          return_url: p.get('return_url') || null
        }));
      } catch (e) { /* private mode: carry on from memory below */ }
    }
    history.replaceState(null, '', location.pathname + location.search);
  }
  var params = null;
  try { params = JSON.parse(sessionStorage.getItem(KEY) || 'null'); } catch (e) { /* none */ }
  if (!params) return fail('This page is opened by the sign-in window. Start from there.');

  var returnOrigin;
  try {
    var u = new URL(params.return_origin);
    if (!/^https?:$/.test(u.protocol)) throw new Error('scheme');
    returnOrigin = u.origin;
    // Any page can open this one. Only a broker's window is told anything.
    if (brokers.indexOf(returnOrigin) < 0) throw new Error('not a broker');
  } catch (e) { return fail('The sign-in window gave an address this page cannot return to.'); }

  function forget() { try { sessionStorage.removeItem(KEY); sessionStorage.removeItem(VERIFIER); } catch (e) { /* nothing kept */ } }

  function send(payload) {
    // Redirect mode: hand the result back by going to the sign-in window's
    // resume URL, which must belong to the return origin (the same
    // containment postMessage's target origin gives in popup mode). Certs
    // are public objects, so the fragment may carry them.
    if (params.return_url) {
      var ok = false;
      try { ok = new URL(params.return_url).origin === returnOrigin; } catch (e) { /* not a URL */ }
      if (!ok) return fail('The sign-in window gave an address this page cannot return to.');
      forget();
      var back = payload.type === 'browserid:device_certs'
        ? '#device_cert=' + encodeURIComponent(payload.device_cert) +
          '&config_cert=' + encodeURIComponent(payload.config_cert)
        : '#device_error=' + encodeURIComponent(payload.reason || 'refused');
      location.replace(params.return_url + back);
      return;
    }
    if (!window.opener) return fail('The sign-in window is gone. Close this one and try again.');
    window.opener.postMessage(payload, returnOrigin);
    forget();
    window.close();
  }

  function json(res) {
    return res.json().then(function (body) { return { ok: res.ok, body: body }; });
  }
  function ticket(body) {
    return fetch('/device-authorize/ticket', {
      method: 'POST',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: JSON.stringify(body)
    }).then(json).then(function (r) { return r.ok && r.body.ticket ? r.body : null; });
  }

  function b64(bytes) {
    var s = '';
    new Uint8Array(bytes).forEach(function (b) { s += String.fromCharCode(b); });
    return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  }
  // The site's address that asks who is signed in there and comes back here
  // with a code, which is worth something only with the verifier kept here.
  var tripPath = '/device-authorize/from-app';
  function planTrip() {
    var verifier = b64(crypto.getRandomValues(new Uint8Array(32)));
    sessionStorage.setItem(VERIFIER, verifier);
    return crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier)).then(function (d) {
      tripPath = '/device-authorize/from-app?challenge=' + b64(d);
    });
  }

  // { ticket, identity } of the person, null if nobody is signed in, or GONE:
  // the page is on its way to the site.
  var GONE = {};
  function whoIsIt() {
    var proof = params.parent_presentation;
    if (proof) {
      params.parent_presentation = null; // one attempt
      try { sessionStorage.setItem(KEY, JSON.stringify(params)); } catch (e) { /* in memory only */ }
      return ticket({ presentation: proof }).then(function (who) { return who || askSite(); });
    }
    return askSite();
  }
  function askSite() {
    var kept = null;
    try { kept = sessionStorage.getItem(VERIFIER); sessionStorage.removeItem(VERIFIER); } catch (e) { /* none */ }
    var answer = fromSite;
    fromSite = null;
    // A new trip is planned whatever comes of this one: the links below take it.
    return planTrip().then(function () {
      if (!answer) {
        location.replace(site + tripPath);
        return GONE;
      }
      return answer.code && kept ? ticket({ code: answer.code, verifier: kept }) : null;
    });
  }

  whoIsIt().then(function (who) {
    if (who === GONE) return;
    var popup = window.opener && !params.return_url;
    if (!who) {
      // Popup mode: report it and leave the sign-in window to send the
      // person back to its list of addresses. Signing in from inside this
      // popup would reuse that window and strand it.
      if (popup) {
        send({ type: 'browserid:device_error', reason: 'not_signed_in', device_pubkey: params.device_pubkey });
        return fail('This browser is not signed in to Dulybound. Go back to the sign-in window and ' +
          'choose the address you use to sign in to Dulybound.');
      }
      return fail('This browser is not signed in to Dulybound. Sign in with the address your handle ' +
        'belongs to, and you come straight back here.',
        { text: 'Sign in to Dulybound', href: site + '/sign-in?next=' + encodeURIComponent(tripPath) });
    }
    if (!who.identity) {
      if (popup) {
        send({ type: 'browserid:device_error', reason: 'no_handle', device_pubkey: params.device_pubkey });
        return fail('You have not chosen a handle at Dulybound yet.');
      }
      return fail('You have not chosen a handle at Dulybound yet.',
        { text: 'Choose a handle', href: site + '/welcome/handle?next=' + encodeURIComponent(tripPath) });
    }
    // A service's own address, handle+name@…, is asked for the same way, when
    // its owner approves it at the broker. The server decides who may have it.
    var asked = String(params.email).toLowerCase();
    var mine = who.identity.toLowerCase();
    var isService = asked.indexOf('+') > 0 && asked.replace(/\+[^@]*@/, '@') === mine;
    if (asked !== mine && !isService) {
      return fail('This browser is signed in to Dulybound as ' + who.identity + ', and the sign-in asked for ' +
        params.email + '. Sign out at Dulybound, sign in as the other person, and try again.');
    }

    // The two certs for `holder`.
    function issuePair(holder) {
      // The server issues only for a broker's window: it is told where the
      // certs will go, which is the one place this page sends them.
      var body = { device_pubkey: params.device_pubkey, config_pubkey: params.config_pubkey, return_origin: returnOrigin };
      if (holder) body.holder = holder;
      if (isService) body.identity = asked;
      return fetch('/device_cert', {
        method: 'POST',
        headers: { 'content-type': 'application/json', accept: 'application/json', 'x-dulybound-ticket': who.ticket },
        body: JSON.stringify(body)
      }).then(json);
    }
    function reasonOf(res) { return (res.body && res.body.error) || 'issuance failed'; }
    function certsOf(res) {
      return { type: 'browserid:device_certs', device_cert: res.body.device_cert, config_cert: res.body.config_cert };
    }
    function issued(res) { return res.ok && res.body.device_cert && res.body.config_cert; }

    return issuePair(params.holder).then(function (res) {
      if (!issued(res)) {
        send({ type: 'browserid:device_error', reason: reasonOf(res) });
        return fail((isService ? asked + ' could not be approved: ' : 'Your handle could not be set up on this browser: ') + reasonOf(res));
      }
      // Hold mode (popup only): post the certs and stay open for one re-issue.
      // The sign-in window may learn the account's own holder for its
      // browsers, and signing the same keys again under it avoids a second one.
      if (params.hold && popup) {
        say('Done. Finishing the sign-in.');
        window.opener.postMessage(certsOf(res), returnOrigin);
        var closer = setTimeout(function () { window.close(); }, 60 * 1000);
        window.addEventListener('message', function onHold(ev) {
          if (ev.origin !== returnOrigin) return;
          var d = ev.data;
          if (!d || typeof d !== 'object') return;
          if (d.type === 'browserid:done') {
            clearTimeout(closer);
            window.removeEventListener('message', onHold);
            forget();
            window.close();
          } else if (d.type === 'browserid:reissue' && d.holder) {
            clearTimeout(closer);
            window.removeEventListener('message', onHold);
            say('Finishing the sign-in.');
            issuePair(String(d.holder)).then(function (res2) {
              window.opener.postMessage(
                issued(res2) ? certsOf(res2) : { type: 'browserid:device_error', reason: reasonOf(res2) },
                returnOrigin);
              forget();
              window.close();
            });
          }
        });
        return;
      }
      say('Done. Taking you back.');
      send(certsOf(res));
    });
  }).catch(function () { fail('Something went wrong. Close this window and try again.'); });
})();
