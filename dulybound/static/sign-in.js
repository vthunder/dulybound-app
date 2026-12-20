// Signing in, from any page a signed-out visitor sees (base.html loads this
// with the broker's include.js, which sets up navigator.id).
//
// Anything marked data-sign-in (the nav bar's "Sign in", a "Sign in" link in a
// page, the button on the sign-in page) opens the broker's sign-in window at
// once, where the person chooses the email to sign in with. The presentation
// it returns is posted to this server, which verifies it and opens the
// session; then the person goes on: to data-next if the element has one, to
// the overview from the home page, and otherwise stays on the page they are on.
// A sign-in that does not finish lands on /sign-in?failed=…, which says so.
//
// A connect link's own card (form#sign-in, with an email field) works the
// same way and shows its outcome in place.
(function () {
  'use strict';
  var KEY = 'dulybound_sign_in_next';
  var form = document.getElementById('sign-in');
  var signedIn = document.getElementById('signed-in');
  var notFinished = document.getElementById('not-finished');
  var why = document.getElementById('why');
  var finishing = false;

  function show(el, on) { if (el) el.style.display = on ? '' : 'none'; }

  function here() { return location.pathname + location.search; }

  // Where a sign-in started on this page leads.
  function nextFor(el) {
    var named = el && el.getAttribute('data-next');
    if (named) return named;
    if (location.pathname === '/' || location.pathname === '/sign-in') return '/overview';
    return here();
  }

  function remember(next) { try { sessionStorage.setItem(KEY, next); } catch (e) { /* private mode */ } }
  function remembered() {
    var next = null;
    try { next = sessionStorage.getItem(KEY); sessionStorage.removeItem(KEY); } catch (e) { /* none */ }
    return next || nextFor(form);
  }

  function failed(code, next) {
    finishing = false;
    if (notFinished) {
      var words = { refused: 'The sign-in could not be verified.', unloaded: 'The sign-in window could not be opened.' };
      if (why) { why.textContent = words[code] || ''; show(why, !!words[code]); }
      show(signedIn, false);
      show(notFinished, true);
      return;
    }
    location.assign('/sign-in?failed=' + encodeURIComponent(code) + '&next=' + encodeURIComponent(next));
  }

  // Hand the presentation to the server. Runs once, however it arrived.
  function finish(presentation, next) {
    if (finishing || !presentation) return;
    finishing = true;
    show(notFinished, false);
    fetch('/session/from-presentation', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: JSON.stringify({ presentation: presentation })
    }).then(function (res) {
      return res.json().then(function (body) { return { ok: res.ok, body: body }; });
    }).then(function (res) {
      if (!res.ok) return failed('refused', next);
      // Someone new chooses a handle first, then goes on.
      var to = res.body.handle ? next : '/welcome/handle?next=' + encodeURIComponent(next);
      if (signedIn) {
        var confirmed = document.getElementById('confirmed');
        if (confirmed) confirmed.textContent = res.body.email;
        var go = document.getElementById('go');
        if (go) { go.textContent = 'Continue'; go.setAttribute('href', to); }
        show(form, false);
        show(signedIn, true);
        return setTimeout(function () { location.assign(to); }, 900);
      }
      if (to === here()) location.reload(); else location.assign(to);
    }).catch(function () { failed('failed', next); });
  }

  var id = navigator.id;
  var ready = !!id && typeof id.request === 'function';

  // On a phone the sign-in window can turn into a full-page trip away and
  // back. The page that asked is gone by then, so the presentation arrives
  // here instead of at the promise below.
  if (ready) {
    try {
      id.watch({
        loggedInUser: null,
        onlogin: function (presentation) { finish(presentation, remembered()); },
        onlogout: function () {}
      });
    } catch (e) { /* the request below still works without it */ }
  }

  function open(next, hint) {
    if (finishing) return;
    if (!ready) return failed('unloaded', next);
    var args = {};
    if (hint) args.email = hint;
    remember(next);
    var asked;
    try { asked = id.request('login', args); }
    catch (err) { return failed('failed', next); }
    asked.then(function (r) {
      if (r && r.presentation) return finish(r.presentation, next);
    }, function (err) {
      // A window already open is not a second failure.
      if (err && err.error === 'busy') return;
      failed(err && err.error === 'cancelled' ? 'closed' : 'failed', next);
    });
  }

  document.addEventListener('click', function (e) {
    var el = e.target && e.target.closest ? e.target.closest('[data-sign-in]') : null;
    if (!el) return;
    e.preventDefault();
    open(nextFor(el), '');
  });

  if (form) {
    var again = document.getElementById('again');
    if (again) again.setAttribute('href', here());
    form.addEventListener('submit', function (e) {
      e.preventDefault();
      var email = document.getElementById('email');
      open(nextFor(form), email ? email.value.trim() : '');
    });
  }
})();
