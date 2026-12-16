/**
 * Whether the app window can be seen. WebView2 reports a minimized window, or one hidden in the
 * tray, as visible, so the desktop shell says it (`window-visible`). Anything only a visible
 * window can receive (focus, the mouse, a key) also counts as "visible", so a missed message can
 * never leave the app paused.
 */

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
let visible = typeof document === "undefined" || document.visibilityState !== "hidden";
const listeners = new Set<() => void>();

export function windowVisible(): boolean {
  return visible;
}

/** Calls `back` every time the window comes back. */
export function onWindowVisible(back: () => void): () => void {
  listeners.add(back);
  return () => void listeners.delete(back);
}

export function setWindowVisible(v: boolean) {
  if (v === visible) return;
  visible = v;
  // Stops CSS animations too (app.css).
  if (typeof document !== "undefined") document.documentElement.toggleAttribute("data-hidden", !v);
  if (v) for (const l of [...listeners]) l();
}

if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => setWindowVisible(document.visibilityState !== "hidden"));
  const seen = () => setWindowVisible(true);
  for (const e of ["focus", "pointermove", "pointerdown", "keydown"]) window.addEventListener(e, seen, { passive: true, capture: true });
  if (inTauri)
    void import("@tauri-apps/api/event")
      .then(({ listen }) => listen<boolean>("window-visible", ({ payload }) => setWindowVisible(payload)))
      .catch(() => undefined);
}
