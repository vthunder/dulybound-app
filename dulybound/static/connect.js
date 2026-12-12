// The request screen of a connect link (pages/connect.html): Allow stays off
// until the person says the code on the page is the code their agent shows.
// ("It does not match" is a plain submit: it closes the link.) The server
// refuses an Allow without the answer, whatever this script does.
(function () {
  'use strict';
  var matches = document.getElementById('code-matches');
  var answer = document.getElementById('matches');
  var allow = document.getElementById('allow');
  var off = document.getElementById('allow-off');
  if (!matches || !answer || !allow) return;
  matches.addEventListener('click', function () {
    answer.value = '1';
    matches.setAttribute('aria-pressed', 'true');
    matches.style.background = '#141214';
    matches.style.color = '#fffdf6';
    allow.disabled = false;
    allow.style.background = '';
    allow.style.color = '';
    if (off) off.style.display = 'none';
  });
})();
