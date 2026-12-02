// Drag-carry badge (shell window "drag-badge"). The shell sets the label via
// `window.__setBadge(text)`; the first label arrives in the `t` query
// parameter because the window may still be loading when it is created.
(function () {
  var ic = document.getElementById("ic");
  if (ic) {
    ic.innerHTML =
      '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 3v4a1 1 0 0 0 1 1h4"/><path d="M17 21H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h7l5 5v11a2 2 0 0 1-2 2Z"/></svg>';
  }
  var el = document.getElementById("t");
  window.__setBadge = function (text) {
    el.textContent = String(text || "");
  };
  try {
    var t = new URLSearchParams(location.search).get("t");
    if (t) window.__setBadge(t);
  } catch (_) {}
})();
