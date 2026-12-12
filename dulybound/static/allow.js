// The lead-in before the trip to the wallet (pages/allow.html). The server
// files one request at the broker for what Dulybound lacks, with the ceiling
// typed here; on Continue the wallet is opened on that request
// (navigator.id.request("provision", { code, identity }), as the broker's
// include.js defines it); then this page asks the server, every few seconds,
// what the person answered, and goes on when they allowed it.
(function () {
  'use strict';
  var form = document.getElementById('allow');
  if (!form) return;
  var next = form.getAttribute('data-next') || '/settings';
  var csrf = form.getAttribute('data-csrf') || '';
  var ceiling = document.getElementById('ceiling');
  var shown = document.getElementById('ceiling-shown');
  var button = document.getElementById('go');
  var status = document.getElementById('status');
  var otherWay = document.getElementById('other-way');
  var otherLink = document.getElementById('other-link');
  var declined = document.getElementById('declined');
  var waiting = null;
  var busy = false;

  function show(el, on) { el.style.display = on ? '' : 'none'; }
  function say(text) { status.textContent = text || ''; show(status, !!text); }

  // The sentence above the field says what is typed in it.
  ceiling.addEventListener('input', function () {
    var v = ceiling.value.trim();
    shown.textContent = v ? (v.charAt(0) === '$' ? v : '$' + v) : '';
  });

  function post(path, body) {
    return fetch(path, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'content-type': 'application/json', accept: 'application/json', 'x-csrf-token': csrf },
      body: JSON.stringify(body || {})
    }).then(function (res) {
      return res.json().catch(function () { return {}; }).then(function (json) { return { ok: res.ok, body: json }; });
    });
  }

  function stop(text) {
    busy = false;
    clearTimeout(waiting);
    button.disabled = false;
    show(otherWay, false);
    say(text);
  }

  function notAllowed() {
    stop('');
    show(form, false);
    show(declined, true);
  }

  // Ask the server what became of the request, until there is an answer.
  function wait() {
    clearTimeout(waiting);
    waiting = setTimeout(function () {
      post('/api/grants/poll').then(function (res) {
        if (!busy) return; // stopped while this was on its way
        var s = res.body && res.body.status;
        if (s === 'allowed') { say('Allowed. Taking you on.'); location.assign(next); return; }
        if (s === 'declined') return notAllowed();
        if (s === 'expired' || s === 'none') return stop('The request ran out before it was answered. Nothing changed. Continue to try again.');
        if (s === 'failed') return stop('Your identity provider answered, but what it sent could not be used. Nothing changed. Continue to try again.');
        wait();
      }).catch(function () { if (busy) wait(); });
    }, 3000);
  }

  // A browser opens the wallet's window only in answer to a click, so the
  // request is filed ahead of it: when the page loads, and again when the
  // ceiling is changed. (The server uses an open request for the same things
  // again, so this files one per ceiling.) Continue then opens the wallet at
  // once; if the request is not ready yet it is filed first, and a browser
  // that then refuses the window leaves the link to a new tab.
  var filed = null;      // { ceiling, code, identity, verification_uri }
  var filing = null;     // the ceiling a request is being filed for

  function file(value) {
    filing = value;
    return post('/api/grants/request', { ceiling: value }).then(function (res) {
      if (filing === value) filing = null;
      if (!res.ok) return { error: (res.body && res.body.error) || 'That did not work. Nothing changed.' };
      filed = { ceiling: value, code: res.body.code, identity: res.body.identity, verification_uri: res.body.verification_uri };
      return filed;
    });
  }

  function ahead() {
    var value = ceiling.value;
    if (busy || !value.trim() || filing === value || (filed && filed.ceiling === value)) return;
    file(value).catch(function () {});
  }
  ceiling.addEventListener('change', ahead);
  ahead();

  function open(request) {
    otherLink.setAttribute('href', request.verification_uri);
    var id = navigator.id;
    var asked = null;
    if (id && typeof id.request === 'function') {
      try { asked = id.request('provision', { code: request.code, identity: request.identity }); } catch (err) { asked = null; }
    }
    say('Waiting for your answer at your identity provider.');
    if (!asked || typeof asked.then !== 'function') {
      // No wallet on this page: the request can still be answered in a tab.
      show(otherWay, true);
      return wait();
    }
    asked.then(wait, function (err) {
      if (!busy) return;
      if (err && err.error === 'denied') return notAllowed();
      if (err && err.error === 'cancelled') return stop('The window was closed before you answered. Nothing changed. Continue to try again.');
      // Blocked, busy, or a wallet that does not know this kind of request.
      show(otherWay, true);
      wait();
    });
    // The answer may also come while the wallet is still open.
    wait();
  }

  form.addEventListener('submit', function (e) {
    e.preventDefault();
    if (busy) return;
    busy = true;
    button.disabled = true;
    var value = ceiling.value;
    if (filed && filed.ceiling === value) return open(filed);
    say('Asking your identity provider.');
    file(value).then(function (request) {
      if (request.error) return stop(request.error);
      open(request);
    }).catch(function () { stop('That did not work. Nothing changed.'); });
  });

  document.getElementById('try-again').addEventListener('click', function () {
    show(declined, false);
    show(form, true);
    say('');
  });
})();
