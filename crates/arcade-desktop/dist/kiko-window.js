/* Where Kiko's window stands (kiko.js): dragged by its top bar, put away as a small tab at the bottom, and back at the
   same place, also after the window is loaded again. It never leaves the screen: a smaller window or a longer talk pulls
   it back in. By keyboard: the bar takes the arrow keys, and Home puts it back in its corner (so does a double click). */
window.KikoWindow = (() => {
  const KEY = "arcade.kiko.window", GAP = 8;
  const load = () => { try { const c = JSON.parse(localStorage.getItem(KEY) || "{}"); return { x: Number.isFinite(c.x) ? c.x : null, y: Number.isFinite(c.y) ? c.y : null, tab: c.tab === true }; } catch { return { x: null, y: null, tab: false }; } };
  /** The nearest place where a window of w by h is whole on a screen of W by H (its top left corner first). */
  const inside = (x, y, w, h, W, H) => ({ x: Math.max(GAP, Math.min(x, W - w - GAP)), y: Math.max(GAP, Math.min(y, H - h - GAP)) });

  /** h: { panel, bar (its top), btn (the round button, the tab too), closed(): called when it is put away or closed } */
  function attach(h) {
    let c = load(), drag = null;
    const save = () => { try { localStorage.setItem(KEY, JSON.stringify(c)); } catch { /* private window: for now only */ } };
    const size = () => { const r = h.panel.getBoundingClientRect(); return { w: r.width, h: r.height, x: r.left, y: r.top }; };
    function put() {
      const s = h.panel.style;
      if (c.x === null || h.panel.hidden) { if (c.x === null) s.left = s.top = s.right = s.bottom = ""; return; }
      const z = size(), p = inside(c.x, c.y, z.w, z.h, innerWidth, innerHeight);
      s.left = p.x + "px"; s.top = p.y + "px"; s.right = s.bottom = "auto";
    }
    const move = (x, y) => { const z = size(); Object.assign(c, inside(x, y, z.w, z.h, innerWidth, innerHeight)); put(); };
    const corner = () => { c.x = c.y = null; put(); save(); };

    h.bar.addEventListener("pointerdown", (e) => {
      if (e.button || e.target.closest?.("button, input, a")) return;
      const z = size();
      drag = { id: e.pointerId, dx: e.clientX - z.x, dy: e.clientY - z.y, x: e.clientX, y: e.clientY, moved: false };
      h.bar.setPointerCapture?.(e.pointerId);
    });
    h.bar.addEventListener("pointermove", (e) => {
      if (!drag || e.pointerId !== drag.id) return;
      // (A click that shakes a little is no drag.)
      if (!drag.moved && Math.hypot(e.clientX - drag.x, e.clientY - drag.y) < 4) return;
      drag.moved = true; h.panel.classList.add("drag");
      move(e.clientX - drag.dx, e.clientY - drag.dy);
    });
    const drop = (e) => { if (!drag || (e.pointerId !== undefined && e.pointerId !== drag.id)) return; const moved = drag.moved; drag = null; h.panel.classList.remove("drag"); if (moved) save(); };
    h.bar.addEventListener("pointerup", drop);
    h.bar.addEventListener("pointercancel", drop);
    h.bar.addEventListener("lostpointercapture", drop);
    h.bar.addEventListener("dblclick", (e) => { if (!e.target.closest?.("button, input, a")) corner(); });
    h.bar.addEventListener("keydown", (e) => {
      if (e.target !== h.bar) return;
      const by = { ArrowLeft: [-24, 0], ArrowRight: [24, 0], ArrowUp: [0, -24], ArrowDown: [0, 24] }[e.key];
      if (e.key === "Home") { e.preventDefault(); return corner(); }
      if (!by) return;
      e.preventDefault();
      const z = size(); move(z.x + by[0], z.y + by[1]); save();
    });
    window.addEventListener?.("resize", () => { put(); tab(); });
    // (A card in her talk makes the window bigger: it stays whole on the screen.)
    if (typeof ResizeObserver !== "undefined") new ResizeObserver(() => { if (!h.panel.hidden) put(); }).observe(h.panel);

    // The tab: her round button at the bottom edge, under the place her window had.
    function tab() {
      h.btn.classList.toggle("tab", c.tab);
      if (!c.tab || c.x === null) { h.btn.style.left = h.btn.style.right = ""; return; }
      h.btn.style.left = Math.max(GAP, Math.min(c.x, innerWidth - 110 - GAP)) + "px"; h.btn.style.right = "auto";
    }
    tab();
    return {
      /** Her window is shown: at its place, and the tab is a button again. */
      shown() { c.tab = false; save(); tab(); put(); },
      /** Put away as a tab. */
      minimize() { c.tab = true; save(); h.panel.hidden = true; tab(); h.closed(); h.btn.focus?.(); },
      /** Closed to the round button. */
      close() { c.tab = false; save(); h.panel.hidden = true; tab(); h.closed(); },
      get tab() { return c.tab; },
    };
  }
  return { attach, inside, load };
})();
