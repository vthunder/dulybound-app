// The approve page, once approved: the deal's timeline, from the record,
// every 5 seconds (requests.rs `timeline`).
(function () {
  const box = document.getElementById("timeline");
  if (!box) return;
  const steps = document.getElementById("steps");
  const waiting = document.getElementById("waiting");
  const link = document.getElementById("deal-link");
  let shown = "";
  async function look() {
    try {
      const r = await fetch(box.dataset.src, { headers: { accept: "application/json" }, credentials: "same-origin" });
      if (r.ok) {
        const t = await r.json();
        if (t.found) {
          const key = JSON.stringify(t.steps);
          if (key !== shown) {
            shown = key;
            steps.replaceChildren(...t.steps.map((s) => {
              const li = document.createElement("li");
              const b = document.createElement("span"); b.className = "b"; b.textContent = s.title;
              const when = document.createElement("span"); when.className = "id mut"; when.textContent = " " + s.when;
              const note = document.createElement("div"); note.className = "sm"; note.textContent = s.note;
              li.append(b, when, note);
              return li;
            }));
          }
          link.href = t.href; link.hidden = false;
          waiting.hidden = true;
          if (t.stamp === "Paid" || t.stamp === "Settled" || t.stamp === "Ended") return;
        }
      }
    } catch (_) { /* try again */ }
    setTimeout(look, 5000);
  }
  look();
})();
