// Applies a stored theme before first paint. External file so the CSP needs no inline script.
try {
  var t = localStorage.getItem("theme");
  if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
} catch (e) {}
