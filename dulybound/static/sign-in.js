// The sign-in page. Opens the broker's sign-in window (include.js sets up
// navigator.id), posts the presentation it returns to this server, which
// verifies it and opens the session, then goes on to where the person was
// heading.
(function () {
  'use strict';
  var form = document.getElementById('sign-in');
  if (!form) return;
  var next = form.getAttribute('data-next') || '/overview';
  var email = document.getElementById('email');
  var button = form.querySelector('button');
  var signedIn = document.getElementById('signed-in');
  var notFinished = document.getElementById('not-finished');
  var why = document.getElementById('why');
  var finishing = false;

  document.getElementById('again').setAttribute('href', location.pathname + location.search);

  function show(el, on) { el.style.display = on ? '' : 'none'; }

  function failed(reason) {
    finishing = false;
    button.disabled = false;
    why.textContent = reason || '';
    show(why, !!reason);
    show(signedIn, false);
    show(notFinished, true);
  }

  // Hand the presentation to the server. Runs once, however it arrived.
  function finish(presentation) {
    if (finishing || !presentation) return;
    finishing = true;
    button.disabled = true;
    show(notFinished, false);
    fetch('/session/from-presentation', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: JSON.stringify({ presentation: presentation })
    }).then(function (res) {
      return res.json().then(function (body) { return { ok: res.ok, body: body }; });
    }).then(function (res) {
      if (!res.ok) return failed(res.body && res.body.error);
      document.getElementById('confirmed').textContent = res.body.email;
      if (next !== '/overview') {
        document.getElementById('taking').textContent = 'Taking you back to where you were.';
        var go = document.getElementById('go');
        go.textContent = 'Continue';
        go.setAttribute('href', next);
      }
      show(form, false);
      show(signedIn, true);
      setTimeout(function () { location.assign(next); }, 900);
    }).catch(function () { failed(''); });
  }

  var id = navigator.id;
  if (!id || typeof id.request !== 'function') {
    form.addEventListener('submit', function (e) {
      e.preventDefault();
      failed('The sign-in window could not be loaded.');
    });
    return;
  }

  // On a phone the sign-in window can turn into a full-page trip away and
  // back. The page that asked is gone by then, so the presentation arrives
  // here instead of at the promise below.
  try {
    id.watch({
      loggedInUser: null,
      onlogin: function (presentation) { finish(presentation); },
      onlogout: function () {}
    });
  } catch (e) { /* the request below still works without it */ }

  form.addEventListener('submit', function (e) {
    e.preventDefault();
    if (finishing) return;
    var args = {};
    var hint = email.value.trim();
    if (hint) args.email = hint;
    var asked;
    try { asked = id.request('login', args); }
    catch (err) { return failed(''); }
    button.disabled = true;
    asked.then(function (r) {
      if (r && r.presentation) return finish(r.presentation);
      button.disabled = false;
    }, function (err) {
      button.disabled = false;
      // Closing the window is not a failure to explain.
      if (err && (err.error === 'cancelled' || err.error === 'busy')) return;
      failed('');
    });
  });
})();
