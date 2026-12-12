// Choosing a handle: the line under the field says whether what is typed is
// free, as it is typed. The server decides again when the form is saved.
(function () {
  'use strict';
  var input = document.getElementById('handle');
  var line = document.getElementById('handle-line');
  if (!input || !line) return;
  var timer = null;
  var asked = 0;

  function check() {
    var value = input.value.trim();
    if (!value || value === '@') { line.textContent = ''; return; }
    var mine = ++asked;
    fetch('/api/handles/check?handle=' + encodeURIComponent(value), {
      credentials: 'same-origin',
      headers: { accept: 'application/json' }
    }).then(function (res) { return res.json(); }).then(function (body) {
      if (mine !== asked) return; // an answer to something typed over since
      line.textContent = body.ok ? '@' + body.handle + ' is free.' : (body.reason || '');
    }).catch(function () { /* the save still checks */ });
  }

  input.addEventListener('input', function () {
    clearTimeout(timer);
    timer = setTimeout(check, 300);
  });
})();
