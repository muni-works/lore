// ---- the atlas as navigation: walk mode, the reading trail, "near here, unread" ----
// Built on the shared map in app.js, which hands over its API in an "atlas-ready" event and
// draws whatever this module puts in root.onAtlasDraw. Nothing here talks to the server about
// what you have read: the trail lives only in this browser's localStorage.
(() => {
  "use strict";
  const KEY = "lore.trail", OFF = "lore.trail.off", MAX = 400;
  const store = {
    get() { try { const v = JSON.parse(localStorage.getItem(KEY) || "[]"); return Array.isArray(v) ? v : []; } catch { return []; } },
    set(v) { try { localStorage.setItem(KEY, JSON.stringify(v.slice(-MAX))); } catch {} },
    off() { try { return localStorage.getItem(OFF) === "1"; } catch { return false; } },
    pause(on) { try { on ? localStorage.setItem(OFF, "1") : localStorage.removeItem(OFF); } catch {} },
    clear() { try { localStorage.removeItem(KEY); } catch {} },
  };
  // entries: { s: base slug, t: title, p: [x,y,z] on the map built at b, at: ms }
  const record = (self, built) => {
    if (!self || store.off()) return;
    const [x, y, z, t, s] = self, v = store.get();
    if (v.length && v[v.length - 1].s === s) return;   // a reload or a level switch is the same visit
    v.push({ s, t, p: [x, y, z], b: built, at: Date.now() });
    store.set(v);
  };
  const readSet = () => new Set(store.get().map((e) => e.s));
  const slugOf = (href) => { try { return decodeURIComponent(new URL(href, location.href).pathname.replace(/^\/article\//, "")); } catch { return ""; } };
  const dotsOf = (list) => (list || []).map(([x, y, z, title, slug, cos]) => ({ p: [x, y, z], title, href: slug ? "/article/" + encodeURIComponent(slug) : "", slug, cos }));
  const mk = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };

  // one key handler for the page, however many times the map is booted (articles swap in place)
  let active = null;
  document.addEventListener("keydown", (e) => {
    if (!active || !active.walking()) return;
    if (e.altKey || e.metaKey || e.ctrlKey || /input|textarea|select/i.test(document.activeElement?.tagName || "")) return;
    const dirs = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };
    let done = true;
    if (dirs[e.key]) active.aim(dirs[e.key]);
    else if (e.key === "Enter" || e.key === " ") active.hop();
    else if (e.key === "Backspace") active.back();
    else if (e.key === "Escape") active.stop();
    else if (e.key === "o") active.read();
    else if (e.key === "Tab") active.cycle(e.shiftKey ? -1 : 1);
    else done = false;
    if (done) { e.preventDefault(); e.stopImmediatePropagation(); }
  }, true);

  document.addEventListener("atlas-ready", (ev) => {
    const root = ev.target, { api, mode, data, show } = ev.detail, built = root.dataset.built;
    if (root.dataset.nav) return; root.dataset.nav = "1";
    if (mode === "article") record(data.self, built);

    // ---- what is drawn on top: the trail (faint, older fades), and a walk's own path (accent) ----
    let walk = null;   // { path: [dot...], at: data, near: [dot], sel: dot }
    const css = (n) => getComputedStyle(document.documentElement).getPropertyValue(n).trim();
    root.onAtlasDraw = (g, project, d) => {
      if (!store.off()) {
        const pts = store.get().filter((e) => e.b === built).slice(-60).map((e) => project(e.p));
        if (pts.length > 1) {
          g.strokeStyle = css("--fg"); g.lineWidth = 1; g.setLineDash([2, 3]);
          for (let i = 1; i < pts.length; i++) {
            g.globalAlpha = 0.12 + 0.4 * (i / pts.length);
            g.beginPath(); g.moveTo(pts[i - 1][0], pts[i - 1][1]); g.lineTo(pts[i][0], pts[i][1]); g.stroke();
          }
          g.setLineDash([]);
        }
        pts.forEach((q, i) => {
          g.globalAlpha = 0.25 + 0.6 * ((i + 1) / pts.length);
          g.strokeStyle = css("--fg"); g.beginPath(); g.arc(q[0], q[1], 3, 0, Math.PI * 2); g.stroke();
        });
      }
      if (walk && walk.path.length > 1) {
        const pts = walk.path.map((t) => project(t.p));
        g.globalAlpha = 0.9; g.strokeStyle = css("--ac"); g.lineWidth = 2;
        g.beginPath(); pts.forEach((q, i) => (i ? g.lineTo(q[0], q[1]) : g.moveTo(q[0], q[1]))); g.stroke();
        g.lineWidth = 1;
      }
    };
    api.redraw();
    if (mode !== "article") return;

    // ---- the panel under the map: walk, trail controls, near here and unread ----
    const wrap = root.closest(".amap-wrap") || root.parentElement;
    const bar = mk("div", "anav");
    const walkBtn = mk("button", "anav-walk", "walk ⇢"); walkBtn.type = "button";
    walkBtn.title = "Hop from neighbour to neighbour on the map (arrows choose, enter hops, backspace steps back)";
    const trailBtn = mk("button", "anav-trail"); trailBtn.type = "button";
    const clearBtn = mk("button", "anav-clear", "forget"); clearBtn.type = "button";
    clearBtn.title = "Forget the reading trail kept in this browser";
    const note = mk("span", "anav-note", "kept only in this browser");
    bar.append(walkBtn, trailBtn, clearBtn, note);
    const unreadBox = mk("div", "anav-unread");
    root.after(bar, unreadBox);
    const syncTrail = () => {
      const n = store.get().length, off = store.off();
      trailBtn.textContent = off ? "trail paused" : `trail · ${n} read`;
      trailBtn.title = off ? "Start keeping the reading trail again" : "Pause the reading trail";
      trailBtn.classList.toggle("off", off);
      clearBtn.hidden = !n;
      api.redraw();
    };
    trailBtn.addEventListener("click", () => { store.pause(!store.off()); syncTrail(); unread(); });
    clearBtn.addEventListener("click", () => { store.clear(); syncTrail(); unread(); });

    // near the spot shown (the article, or where a walk has got to), not yet read
    let here = { self: dotsOf([data.self])[0], near: dotsOf(data.near), links: dotsOf(data.links) };
    const unread = () => {
      const read = readSet(), self = here.self.slug;
      const list = here.near.filter((t) => t.slug && t.slug !== self && !read.has(t.slug)).slice(0, 6);
      unreadBox.replaceChildren();
      if (!list.length) return;
      unreadBox.append(mk("h3", "", walk ? `near ${here.self.title}, unread` : "near here, unread"));
      const ol = mk("ol");
      for (const t of list) {
        const li = mk("li"), a = mk("a", "", t.title); a.href = t.href;
        a.addEventListener("mouseenter", () => api.ringDot(t)); a.addEventListener("mouseleave", () => api.ringDot(null));
        li.append(a);
        if (typeof t.cos === "number") li.append(mk("span", "anav-cos", t.cos.toFixed(2)));
        ol.append(li);
      }
      unreadBox.append(ol);
    };

    // ---- walk mode: the map's centre hops to a neighbour; the page stays where it is ----
    const wbar = mk("div", "anav-wbar"); wbar.hidden = true;
    const wtitle = mk("a", "anav-wtitle"), wsel = mk("span", "anav-wsel");
    const b = (text, label, fn) => { const e = mk("button", "", text); e.type = "button"; e.setAttribute("aria-label", label); e.addEventListener("pointerdown", (ev) => ev.stopPropagation()); e.addEventListener("click", (ev) => { ev.stopPropagation(); fn(); }); return e; };
    const prev = b("‹", "Previous neighbour", () => cycle(-1)), next = b("›", "Next neighbour", () => cycle(1));
    const hopBtn = b("hop", "Hop to the chosen neighbour", () => hop()), backBtn = b("back", "Step back", () => back());
    const stopBtn = b("done ×", "Stop walking", () => stop());
    wbar.append(wtitle, mk("span", "anav-sep", "→"), prev, wsel, next, hopBtn, backBtn, stopBtn);
    wbar.addEventListener("pointerdown", (e) => e.stopPropagation());
    root.append(wbar);

    const choose = (t) => { walk.sel = t || null; api.ringDot(walk.sel); wsel.textContent = t ? t.title : "—"; wsel.title = t ? t.title : ""; hopBtn.disabled = !t; };
    const place = (d, push) => {
      const me = dotsOf([d.self])[0], near = dotsOf(d.near), links = dotsOf(d.links);
      here = { self: me, near, links };
      api.setCenter(me.p); api.setHits([me]); api.setNeighbours(near); api.setLinks(links); api.fit();
      if (push) walk.path.push(me);
      wtitle.textContent = me.title; wtitle.href = me.href; wtitle.title = "Read " + me.title;
      backBtn.disabled = walk.path.length < 2;
      const read = readSet();
      choose(near.find((t) => !read.has(t.slug)) || near[0]);
      unread();
    };
    const walking = () => !!walk;
    const start = () => {
      if (walk) return;
      show("map");
      walk = { path: [] };
      root.classList.add("walking"); wbar.hidden = false; walkBtn.classList.add("on");
      api.open();
      place(data, true);
      active = ctl;
    };
    const stop = () => {
      if (!walk) return;
      walk = null; root.classList.remove("walking"); wbar.hidden = true; walkBtn.classList.remove("on");
      // back to the article's own neighbourhood
      here = { self: dotsOf([data.self])[0], near: dotsOf(data.near), links: dotsOf(data.links) };
      api.setCenter(here.self.p); api.setHits([here.self]); api.setNeighbours(here.near); api.setLinks(here.links); api.fit();
      api.ringDot(null); unread(); api.redraw();
      if (active === ctl) active = null;
    };
    const hopTo = async (t) => {
      if (!t || !t.slug) return;
      try {
        const r = await fetch("/api/atlas/around?slug=" + encodeURIComponent(t.slug));
        if (!r.ok) throw 0;
        if (walk) place(await r.json(), true);
      } catch { location.href = t.href; }
    };
    const hop = () => walk && hopTo(walk.sel);
    const back = () => {
      if (!walk || walk.path.length < 2) return;
      walk.path.pop();
      const to = walk.path.pop();
      hopTo(to);
    };
    const cycle = (k) => {
      if (!walk || !here.near.length) return;
      const i = here.near.indexOf(walk.sel);
      choose(here.near[(i + k + here.near.length) % here.near.length]);
    };
    // the neighbour lying most nearly in the direction pressed, on screen
    const aim = ([dx, dy]) => {
      if (!walk) return;
      const c = api.project(here.self.p);
      let best = null, bs = -Infinity;
      for (const t of here.near) {
        if (t === walk.sel && here.near.length > 1) continue;
        const q = api.project(t.p), vx = q[0] - c[0], vy = q[1] - c[1], d = Math.hypot(vx, vy) || 1;
        const cos = (vx * dx + vy * dy) / d;
        if (cos < 0.35) continue;
        const s = cos - d / 2000;
        if (s > bs) { bs = s; best = t; }
      }
      if (best) choose(best);
    };
    const read = () => { if (walk) location.href = here.self.href; };
    const ctl = { walking, aim, hop, back, stop, read, cycle };
    // on the map, a dot opened while walking is hopped to instead (touch: the first tap names it)
    root.onAtlasPick = (t) => { if (!walk) return false; if (t.slug === undefined) t = here.near.find((n) => n.href === t.href) || here.links.find((n) => n.href === t.href) || t; t.slug = t.slug || slugOf(t.href); hopTo(t); return true; };
    walkBtn.addEventListener("click", () => (walk ? stop() : start()));
    // the page's map closing (narrow screens) ends the walk too
    new MutationObserver(() => { if (walk && root.classList.contains("amap") && !root.classList.contains("open") && matchMedia("(max-width: 899px)").matches) stop(); })
      .observe(root, { attributes: true, attributeFilter: ["class"] });
    syncTrail(); unread();
  });
})();
