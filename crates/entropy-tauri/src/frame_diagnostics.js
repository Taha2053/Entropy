// Included only by the opt-in native frame-diagnostics feature and environment.
(() => {
  const originalRequest = window.requestAnimationFrame;
  const originalCancel = window.cancelAnimationFrame;
  const pending = new Set();
  let requested = 0;
  let fired = 0;
  let cancelled = 0;
  const request = (callback) => {
    requested++;
    const id = originalRequest.call(window, (now) => {
      pending.delete(id);
      fired++;
      callback.call(window, now);
    });
    pending.add(id);
    return id;
  };
  const cancel = (id) => {
    if (pending.delete(id)) cancelled++;
    originalCancel.call(window, id);
  };
  window.requestAnimationFrame = request;
  window.cancelAnimationFrame = cancel;
  const timer = setInterval(() => {
    if (document.visibilityState !== "visible" || !window.__TAURI_INTERNALS__?.invoke) return;
    window.__TAURI_INTERNALS__.invoke("plugin:event|emit", {
      event: "entropy-frame-sample",
      payload: { requested, fired, cancelled, pending: pending.size, visible: true },
    }).catch((error) => console.error("frame diagnostic event failed", error));
  }, 500);
  const deadline = setTimeout(stop, 30000);
  function stop() {
    clearInterval(timer);
    clearTimeout(deadline);
    if (window.requestAnimationFrame === request) window.requestAnimationFrame = originalRequest;
    if (window.cancelAnimationFrame === cancel) window.cancelAnimationFrame = originalCancel;
    delete window.__entropyStopFrameProbe;
  }
  window.__entropyStopFrameProbe = stop;
})();
