// lore reader. Everything here is an enhancement: with scripts off, every page still
// works through plain links and a form.
(() => {
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const input = $("#q");
  const list = $("#suggest");

  // ---- theme: system setting until the reader picks one -------------------
  const themeBtn = $("#theme");
  if (themeBtn) themeBtn.addEventListener("click", () => {
    const root = document.documentElement;
    const dark = root.dataset.theme
      ? root.dataset.theme === "dark"
      : matchMedia("(prefers-color-scheme: dark)").matches;
    root.dataset.theme = dark ? "light" : "dark";
    try { localStorage.setItem("theme", root.dataset.theme); } catch {}
  });

  // ---- suggestions under the header search --------------------------------
  let timer = 0, seq = 0;
  const closeList = () => { list.hidden = true; list.replaceChildren(); };
  const renderList = (q, items) => {
    const rows = items.map((it) => {
      const li = document.createElement("li");
      const a = document.createElement("a");
      a.href = "/article/" + encodeURIComponent(it.slug);
      const t = document.createElement("span");
      t.className = "sg-title"; t.textContent = it.title;
      const l = document.createElement("span");
      l.className = "sg-lead"; l.textContent = it.lead;
      a.append(t, l); li.append(a);
      return li;
    });
    const li = document.createElement("li");
    li.className = "sg-all";
    const a = document.createElement("a");
    a.href = "/search?q=" + encodeURIComponent(q);
    a.textContent = "search everything for “" + q + "” ↵";
    li.append(a);
    list.replaceChildren(...rows, li);
    list.hidden = false;
  };
  if (input && list) {
    input.addEventListener("input", () => {
      const q = input.value.trim();
      clearTimeout(timer);
      if (!q) { seq++; closeList(); return; }
      const mine = ++seq;
      timer = setTimeout(async () => {
        try {
          const r = await fetch("/api/suggest?q=" + encodeURIComponent(q));
          const items = await r.json();
          if (mine === seq && input.value.trim() === q) renderList(q, items);
        } catch {}
      }, 140);
    });
    const form = input.form;
    form.addEventListener("keydown", (e) => {
      if (e.key === "Escape") { closeList(); input.blur(); return; }
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
      const links = $$("a", list);
      if (!links.length) return;
      const i = links.indexOf(document.activeElement);
      const next = e.key === "ArrowDown" ? i + 1 : i - 1;
      e.preventDefault();
      if (next < 0) input.focus(); else if (next < links.length) links[next].focus();
    });
    document.addEventListener("click", (e) => { if (!form.contains(e.target)) closeList(); });
  }

  // ---- contents rail: mark the section in view ----------------------------
  let io = null;
  const watchToc = () => {
    if (io) io.disconnect();
    const links = $$(".rail a");
    if (links.length) return;   // tracked on scroll now (tocProgress)
    const byId = new Map(links.map((a) => [a.getAttribute("href").slice(1), a]));
    const vis = new Set();
    io = new IntersectionObserver((es) => {
      for (const e of es) e.isIntersecting ? vis.add(e.target.id) : vis.delete(e.target.id);
      const first = [...byId.keys()].find((id) => vis.has(id));
      if (!first) return;
      links.forEach((a) => a.classList.toggle("active", a === byId.get(first)));
      tocFocus(byId.get(first));
    }, { rootMargin: "-76px 0px -60% 0px" });
    byId.forEach((_, id) => { const h = document.getElementById(id); if (h) io.observe(h); });
  };
  // compact contents: sub-sections only under the active section, active item kept centred
  const tocFocus = (a) => {
    const nav = $(".rail"); if (!nav || !a) return;
    const li = a.parentElement, items = $$("li", nav);
    let i = items.indexOf(li);
    while (i > 0 && !items[i].classList.contains("l2")) i--;
    let j = i + 1;
    items.forEach((x) => x.classList.toggle("show", false));
    while (j < items.length && !items[j].classList.contains("l2")) items[j++].classList.toggle("show", true);
    const ol = $("ol", nav);
    if (ol.scrollHeight > ol.clientHeight + 2) ol.scrollTo({ top: li.offsetTop - ol.offsetTop - ol.clientHeight / 2 + li.offsetHeight / 2, behavior: "smooth" });
  };
  const tocSetup = () => {
    const nav = $(".rail"); if (!nav || nav.classList.contains("js")) return;
    nav.classList.add("js");
    const ol = $("ol", nav);
    const box = document.createElement("div"); box.className = "toc-box";
    const line = document.createElement("span"); line.className = "toc-line"; line.append(document.createElement("i"));
    ol.replaceWith(box); box.append(line, ol);
    nav.classList.toggle("long", ol.scrollHeight > ol.clientHeight + 2);
  };
  const tocProgress = () => {
    const bar = $(".toc-line i"), art = $(".article .prose"); if (!bar || !art) return;
    const r = art.getBoundingClientRect();
    const p = Math.min(1, Math.max(0, (innerHeight * 0.3 - r.top) / r.height));
    bar.style.height = (p * 100).toFixed(1) + "%";
    // the section being read: the last heading above the top fifth of the screen
    const links = $$(".rail a");
    let cur = links[0];
    for (const l of links) {
      const h = document.getElementById(l.getAttribute("href").slice(1));
      if (h && h.getBoundingClientRect().top < innerHeight * 0.2) cur = l;
    }
    if (cur && !cur.classList.contains("active")) {
      links.forEach((l) => l.classList.toggle("active", l === cur));
      tocFocus(cur);
    }
  };
  let tocRaf = 0;
  addEventListener("scroll", () => { if (!tocRaf) tocRaf = requestAnimationFrame(() => { tocRaf = 0; tocProgress(); }); }, { passive: true });
  tocSetup(); tocProgress();
  watchToc();

  // ---- reading levels: switch in place, remember the choice ---------------
  const heads = () => $$(".prose h2, .prose h3, .prose h4");
  // index of the section being read, or -1 while still in the opening text
  const sectionAt = () => {
    let at = -1;
    heads().forEach((h, i) => { if (h.getBoundingClientRect().top < 120) at = i; });
    return at;
  };
  // the address that returns exactly this level, whatever the remembered one is
  const exact = (a) => a.href + "?level=" + a.dataset.level;
  // `url` is fetched; `show`, when given, becomes the visible address (a new history entry)
  const swap = async (url, show) => {
    const main = $("main");
    const at = sectionAt();
    main.classList.add("swapping");
    try {
      const r = await fetch(url, { headers: { "X-Requested-With": "lore" } });
      if (!r.ok) throw new Error(r.status);
      const doc = new DOMParser().parseFromString(await r.text(), "text/html");
      const next = $("main", doc);
      if (!next || !$(".article", next)) throw new Error("not an article");
      main.replaceWith(next);
      document.title = doc.title;
      if (show) history.pushState({ href: url }, "", show);
      const h = heads();
      if (at >= 0 && h.length) h[Math.min(at, h.length - 1)].scrollIntoView();
      else if (!show) scrollTo(0, 0);
      tocSetup(); tocProgress(); watchToc();
      const map = $("#atlas", next); if (map) bootAtlas(map);
      $(".levels a.on")?.focus({ preventScroll: true });
    } catch {
      location.href = url;
    }
  };
  document.addEventListener("click", (e) => {
    const a = e.target.closest?.(".levels a");
    if (!a || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button) return;
    e.preventDefault();
    // remembered for articles opened by their plain address; an explicit level link still wins
    document.cookie = "lvl=" + a.dataset.level + "; path=/; max-age=31536000; samesite=lax";
    if (a.classList.contains("on")) return;
    // note which level this history entry showed, so Back returns to it and not to the preference
    const cur = $(".levels a.on");
    history.replaceState({ href: cur ? exact(cur) : location.href }, "");
    swap(exact(a), a.href);
  });
  addEventListener("popstate", (e) => {
    if (document.body.classList.contains("map-open")) return;   // Back is closing an open map
    if ($(".article")) swap(e.state?.href || location.href, false); else location.reload();
  });

  // ---- prefetch articles on hover -----------------------------------------
  const fetched = new Set();
  let pre = 0;
  document.addEventListener("mouseover", (e) => {
    const a = e.target.closest?.('a[href^="/article/"]');
    // not the level links: what they return depends on the remembered level
    if (!a || a.closest(".levels") || fetched.has(a.href) || a.href === location.href) return;
    clearTimeout(pre);
    pre = setTimeout(() => {
      if (!a.matches(":hover")) return;
      fetched.add(a.href);
      const l = document.createElement("link");
      l.rel = "prefetch"; l.href = a.href;
      document.head.append(l);
    }, 90);
  });

  // ---- link previews: hover card (desktop), bottom sheet (touch) ----------
  const peeks = new Map();
  const peekOf = (slug) => {
    if (!peeks.has(slug)) {
      peeks.set(slug, fetch("/api/peek/" + encodeURIComponent(slug))
        .then((r) => (r.ok ? r.json() : null)).catch(() => { peeks.delete(slug); return null; }));
    }
    return peeks.get(slug);
  };
  const slugOf = (a) => decodeURIComponent(a.getAttribute("href").slice("/article/".length));
  const touch = matchMedia("(hover: none)");
  // placeholder for text on its way: three quiet bars where the opening lines will be
  const waitBars = () => {
    const w = document.createElement("div");
    w.className = "lp-wait"; w.setAttribute("aria-hidden", "true");
    w.append(document.createElement("u"), document.createElement("u"), document.createElement("u"));
    return w;
  };
  let card = null, showT = 0, hideT = 0, cur = null;
  const fmtN = (n) => n.toLocaleString("en-US");
  const fill = (p, a) => {
    if (!card) {
      card = document.createElement("div");
      card.className = "lpeek";
      card.setAttribute("role", "tooltip");
      card.hidden = true;
      card.addEventListener("mouseenter", () => clearTimeout(hideT));
      card.addEventListener("mouseleave", () => hidePeek(120));
      document.body.append(card);
    }
    card.replaceChildren();
    if (p.image) {
      const img = document.createElement("img");
      img.alt = ""; img.loading = "lazy"; img.referrerPolicy = "no-referrer";
      img.onerror = () => img.remove();
      img.src = p.image;
      card.append(img);
    }
    const b = document.createElement("b"); b.textContent = p.title;
    if (p.wait) { card.append(b, waitBars()); return; }
    const meta = [p.source];
    if (p.indeg) meta.push(fmtN(p.indeg) + " link here");
    const i = document.createElement("i"); i.textContent = meta.join(" · ");
    const s = document.createElement("span"); s.textContent = p.lead;
    const open = document.createElement("a");
    open.className = "lp-open"; open.href = a.getAttribute("href"); open.textContent = "open →";
    card.append(b, i, s, open);
  };
  const place = (a) => {
    const r = a.getBoundingClientRect();
    card.classList.remove("sheet");
    card.hidden = false;
    const w = card.offsetWidth, h = card.offsetHeight;
    let x = Math.min(Math.max(8, r.left), innerWidth - w - 8);
    let y = r.bottom + 8;
    if (y + h > innerHeight - 8) y = Math.max(8, r.top - h - 8);
    card.style.left = x + "px"; card.style.top = y + "px";
  };
  const hidePeek = (ms) => {
    clearTimeout(showT); clearTimeout(hideT);
    hideT = setTimeout(() => { if (card) card.hidden = true; cur = null; }, ms);
  };
  document.addEventListener("mouseover", (e) => {
    if (touch.matches) return;
    const a = e.target.closest?.(".prose a.wl, .related a.wl-rel");
    if (!a || a === cur) return;
    clearTimeout(showT); clearTimeout(hideT);
    cur = a;
    showT = setTimeout(async () => {
      let p;
      const got = peekOf(slugOf(a)).then((v) => (p = v));
      // a cached or quick answer shows straight away; a slow one gets the card now, text after
      await Promise.race([got, new Promise((r) => setTimeout(r, 90))]);
      if (cur !== a || !a.matches(":hover")) return;
      if (p === undefined) {
        // the slug reads as the title (plant, carbon-dioxide), so the heading does not change when the text lands
        const t = slugOf(a).replace(/[-_]/g, " ");
        fill({ title: t.charAt(0).toUpperCase() + t.slice(1), wait: true }, a); place(a);
        await got;
        if (cur !== a) return;
        if (!p) { card.hidden = true; return; }
      }
      if (!p) return;
      fill(p, a); place(a);
    }, 260);
  });
  document.addEventListener("mouseout", (e) => {
    if (touch.matches) return;
    const a = e.target.closest?.(".prose a.wl, .related a.wl-rel");
    if (a && !a.contains(e.relatedTarget)) hidePeek(160);
  });
  document.addEventListener("click", async (e) => {
    if (card && !card.hidden && card.classList.contains("sheet") && !card.contains(e.target)) {
      card.hidden = true;
      if (!e.target.closest?.(".prose a.wl")) return;
    }
    if (!touch.matches) return;
    const a = e.target.closest?.(".prose a.wl");
    if (!a || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button) return;
    e.preventDefault();
    const p = await peekOf(slugOf(a));
    if (!p) { location.href = a.href; return; }
    fill(p, a);
    card.classList.add("sheet");
    card.hidden = false;
  });
  document.addEventListener("keydown", (e) => { if (e.key === "Escape" && card) card.hidden = true; });
  addEventListener("scroll", () => { if (card && !card.hidden && !card.classList.contains("sheet")) card.hidden = true; }, { passive: true });

  // ---- keys ---------------------------------------------------------------
  const help = $("#keys");
  document.addEventListener("keydown", (e) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const tag = document.activeElement?.tagName || "";
    if (/input|textarea|select/i.test(tag) || document.activeElement?.closest?.(".search")) return;
    const k = e.key;
    if (k === "/") { e.preventDefault(); input.focus(); input.select(); return; }
    if (k === "?") { if (help) help.hidden = !help.hidden; return; }
    if (k === "Escape") { if (help) help.hidden = true; return; }
    if (k === "r") { location.href = "/random"; return; }
    if (k >= "1" && k <= "9") {
      const a = $$(".levels a")[+k - 1];
      if (a) a.click();
      return;
    }
    if (k !== "j" && k !== "k") return;
    const hits = $$(".hit a");
    if (hits.length) {
      const i = hits.indexOf(document.activeElement);
      const n = Math.max(0, Math.min(hits.length - 1, i + (k === "j" ? 1 : -1)));
      hits[n].focus();
      return;
    }
    const h = heads();
    if (!h.length) return;
    const at = sectionAt();
    const n = k === "j" ? at + 1 : at - 1;
    if (n < 0) scrollTo({ top: 0 }); else if (n < h.length) h[n].scrollIntoView();
  });

  // ---- the atlas: one map, used by the landing, search and article pages ----
  // The corpus as a cloud of flat square points, coloured by region, filling the view.
  // It works like a 3D viewer: drag orbits, scroll or pinch zooms toward the pointer,
  // right-drag or shift-drag pans, double-click zooms in, Esc or reset goes home.
  // Pointing at a point previews its article and draws lines to its nearest articles in
  // meaning; the amber marker is today's article and follows the search box.
  // Elsewhere the same map is lit: the cloud dims, and sets of dots are laid on it: hits (accent,
  // named), neighbours in meaning (faint accent), links (hollow), with lines from a centre when
  // there is one. `createAtlas(section, opts)` resolves to a small API, or null without WebGL.
  //   opts: mode "landing" | "search" | "article"; compact: a strip on narrow screens;
  //         onHover(k): the hit under the pointer (-1 for none)
  //   api:  setHits / setNeighbours / setLinks([{p, title, href}]), setCenter(p),
  //         fit(), focus(k) to ring hit k, reset()
  const createAtlas = async (atlas, o = {}) => {
    const mode = o.mode || "landing", lit = mode !== "landing";
    let hits = [], nbrs = [], lnks = [], center = null;
    let meta, m, reader = null, got = 0, pend = new Uint8Array(0), oldBuf = null;
    // atlas v2 has an overview (any prefix a fair sample; small screens take less) and detail
    // tiles loaded as the map is zoomed; an older atlas has just the one sample. The overview
    // streams in blocks of C points, and the map draws each block as it lands. C is tiny
    // (24 KB), so dots appear with the first bytes and keep arriving at the pace of the network
    const small = matchMedia("(max-width: 899px), (pointer: coarse)").matches;
    const v = "?v=" + atlas.dataset.built, C = 2048;
    // a quiet note from the start: nothing is drawn until the first block lands
    const loadNote = document.createElement("span"); loadNote.className = "atlas-load"; loadNote.textContent = "loading map"; atlas.append(loadNote);
    // overview points not yet fully faded in, as runs: [first, count, time first drawn].
    // Blocks that land between two frames join one run, so a fast network costs one draw
    // per frame, not one per block
    const fresh = [];
    try {
      meta = await fetch("/api/atlas" + v).then((r) => r.json());
      if (meta.overview) {
        m = small ? Math.min(meta.overview, 350000) : meta.overview;
        const res = await fetch(`/api/atlas/overview${v}&n=${m}&c=${C}`);
        if (!res.ok || !res.body) throw 0;
        reader = res.body.getReader();
      } else { oldBuf = new Uint8Array(await fetch("/api/atlas/points" + v).then((r) => r.arrayBuffer())); m = oldBuf.length / 12; }
    } catch { atlas.hidden = true; return null; }
    // room after the overview for detail tiles: SLOTS slots of LEAF points each
    const LEAF = meta.tiles ? meta.leaf || 40000 : 0, SLOTS = meta.tiles ? (small ? 12 : 48) : 0, cap = m + LEAF * SLOTS;
    const ids = new Uint32Array(cap), REG = new Uint8Array(cap), P = new Float32Array(cap * 3);
    // one block: k rowids (u32), k positions (3 x u16), k regions, k sources
    const take = (b, o, k) => {
      const at = got; if (!atlas._first) atlas._first = performance.now();
      new Uint8Array(ids.buffer, at * 4, k * 4).set(b.subarray(o, o + k * 4));
      const raw = new Uint16Array(b.slice(o + k * 4, o + k * 10).buffer);
      for (let i = 0; i < k * 3; i++) P[at * 3 + i] = raw[i] / 32767.5 - 1;
      REG.set(b.subarray(o + k * 10, o + k * 11), at);
      got += k;
      const last = fresh[fresh.length - 1];
      if (last && !last[2] && last[0] + last[1] === at) last[1] += k; else fresh.push([at, k, 0]);
      return [at, k];
    };
    // read until at least one more whole block has landed; returns the blocks taken
    const pump = async () => {
      const done = [];
      while (got < m && !done.length) {
        const { value, done: end } = await reader.read();
        if (value) { const nb = new Uint8Array(pend.length + value.length); nb.set(pend); nb.set(value, pend.length); pend = nb; }
        let o = 0;
        for (;;) { const k = Math.min(C, m - got); if (!k || pend.length - o < k * 12) break; done.push(take(pend, o, k)); o += k * 12; }
        pend = pend.slice(o);
        if (end) { m = got; break; }
      }
      return done;
    };
    try { if (reader) await pump(); else take(oldBuf, 0, m); } catch { atlas.hidden = true; return null; }
    oldBuf = null;
    // which slot holds which tile: {t, n, used}; and the index ranges of drawn points
    const slots = Array.from({ length: SLOTS }, () => ({ t: -1, n: 0, used: 0 }));
    let tiles = [], DETAIL = 2.2;
    // the overview draws its first `budget` points (a fair sample at any size), fewer when frames run slow
    let budget = m;
    const ranges = () => { const r = [[0, Math.min(got, budget)]]; if (z >= DETAIL) for (let s = 0; s < SLOTS; s++) if (slots[s].n) r.push([m + s * LEAF, m + s * LEAF + slots[s].n]); return r; };
    // the first `titled` points carry a title, fetched after the first paint, so previews need no request
    const T = meta.titled || 0, titles = [];
    if (T) fetch("/api/atlas/titles?v=" + atlas.dataset.built).then((r) => r.text()).then((t) => {
      for (const line of t.split("\n")) { const k = line.indexOf("\t"); titles.push([line.slice(0, k), line.slice(k + 1)]); }
    }).catch(() => {});
    // the frame is sized once to the cloud's reach, so it never breathes as it turns
    let reach = 0;
    { const st = Math.max(1, Math.floor(got / 200000)), k = Math.floor(got / st), r = new Float32Array(k);
      for (let i = 0; i < k; i++) { const o = i * st * 3; r[i] = Math.hypot(P[o], P[o + 1], P[o + 2]); } r.sort(); reach = r[Math.floor(k * 0.985)] || 1; }
    const SX = new Float32Array(cap), SY = new Float32Array(cap), SZ = new Float32Array(cap);
    const cv = $("canvas", atlas);
    // the points are drawn by the GPU, which also places them; a plain canvas on top carries
    // the few things drawn by hand: the point under the pointer, its connections, the marker
    const gl = cv.getContext("webgl", { antialias: false, premultipliedAlpha: true, alpha: true });
    if (!gl) { atlas.hidden = true; return null; }
    if (lit) atlas.hidden = false;
    const top = document.createElement("canvas"); top.className = "atlas-top"; cv.after(top);
    const g = top.getContext("2d");
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    const el = (tag, cls, parent = atlas) => { const e = document.createElement(tag); e.className = cls; parent.append(e); return e; };
    const PAL = 8;
    let dirty = true;   // something changed that the next frame must show
    // names on the map: the regions (coloured, always in the running), then smaller places that
    // join in as the map is zoomed. each frame they are laid down most important first, and a
    // name that would overlap one already down waits
    const NREG = meta.labels.length;
    const labels = meta.labels.map(([name, x, y, z], i) => {
      const e = el("span", "atlas-label lv0"); e.textContent = name;
      e.style.setProperty("--sw", `var(--atlas-${(i % PAL) + 1})`);
      return { e, p: [x, y, z], level: 0, rank: i, size: 1e6 };
    });
    (meta.places || []).slice().sort((p, q) => p[4] - q[4] || q[5] - p[5]).forEach(([name, x, y, z, level, size], i) => {
      const e = el("span", `atlas-label place lv${Math.min(level, 4)}`); e.textContent = name;
      labels.push({ e, p: [x, y, z], level, rank: NREG + i, size: size || 1 });
    });
    // within a level, bigger clusters get bigger type
    { const BASE = small ? [11.5, 10.5, 10, 10, 10] : [13, 12, 11.5, 10.5, 10], lo = [], hi = [];
      for (const l of labels) { const v = Math.log2(l.size + 2), k = Math.min(l.level, 4); lo[k] = Math.min(lo[k] ?? v, v); hi[k] = Math.max(hi[k] ?? v, v); }
      for (const l of labels) { const k = Math.min(l.level, 4), t = hi[k] > lo[k] ? (Math.log2(l.size + 2) - lo[k]) / (hi[k] - lo[k]) : 0.5; l.e.style.fontSize = (BASE[k] * (0.9 + 0.22 * t)).toFixed(1) + "px"; } }
    // on a lit map only the few names that hold the most dots stay, as quiet context; the hits
    // carry their own names
    const allLabels = labels.slice();
    const relabel = () => {
      if (!lit) return;
      const dots = [...hits, ...nbrs, ...lnks];
      const held = (p) => dots.filter((h) => Math.hypot(h.p[0] - p[0], h.p[1] - p[1], h.p[2] - p[2]) < 0.08).length;
      const keep = allLabels.map((l) => [held(l.p), l]).filter(([n]) => n > 0).sort((a, b) => b[0] - a[0]).slice(0, 3).map(([, l]) => l);
      for (const l of allLabels) l.e.remove();
      labels.splice(0, labels.length, ...keep);
      keep.forEach((l) => { l.e.className = "atlas-label ctx"; l.level = 0; l.w = 0; atlas.append(l.e); });
      sized = false; dirty = true;
    };
    if (lit) relabel();
    // the top hits named on the map, in the hits' colour
    let htags = [];
    const tagHits = () => {
      htags.forEach((e) => e.remove());
      htags = hits.slice(0, 8).map((t) => { const e = el("a", "atlas-tag hit-tag"); e.textContent = t.title.length > 36 ? t.title.slice(0, 34).trimEnd() + "…" : t.title; e.href = t.href; e.title = t.title;
        e.addEventListener("click", (ev) => ev.preventDefault());   // opened on release, so a drag from a tag still orbits
        return e; });
    };
    var sized = false, hud = null;
    const ptPool = [], tileNames = new Map();   // label sizes, measured once they are on the page
    const flame = el("span", "atlas-flame"), tag = el("a", "atlas-tag"), peek = el("a", "atlas-peek");
    peek.hidden = true;
    const home = mode === "landing" && atlas.dataset.pos
      ? { p: atlas.dataset.pos.split(",").map(Number), title: atlas.dataset.title, href: "/article/" + atlas.dataset.slug }
      : null;
    let target = null, cur = null;
    const mark = (t) => {
      target = t; flame.hidden = tag.hidden = !t;
      if (!t) { cur = null; return; }
      tag.textContent = t.title; tag.href = t.href;
      if (!cur || still) cur = t.p.slice();
      dirty = true;
    };
    mark(home);
    // today's article: its connections arrive after the first paint
    if (home && atlas.dataset.slug) fetch("/api/atlas/near?slug=" + encodeURIComponent(atlas.dataset.slug))
      .then((r) => (r.ok ? r.json() : null)).then((n) => { if (n && n.length) { home.near = n; dirty = true; } }).catch(() => {});

    // ---- colour: every region its own muted tone; hovering a region's name lights it alone ----
    let focus = -1;
    labels.forEach((l, i) => {
      if (i >= NREG) { l.e.addEventListener("click", (e) => { e.stopPropagation(); const [x, y] = local(e); zoomAt(x, y, 2.5); }); return; }
      l.e.addEventListener("pointerenter", () => { focus = i; dirty = true; });
      l.e.addEventListener("pointerleave", () => { if (focus === i) focus = -1; dirty = true; });
      l.e.addEventListener("click", (e) => { e.stopPropagation(); const [x, y] = local(e); zoomAt(x, y, 2.5); });
    });
    // each region its own muted tone; points are translucent, so where they pile up the ground
    // reads denser. a focused region keeps its colour and the rest fade to a dim neutral
    let line = "#fff", acc = "#e9b44c", pal = new Float32Array(24), mu = [0.5, 0.5, 0.5];
    const colours = () => {
      const s = getComputedStyle(document.documentElement);
      const rgb = (v) => { const n = parseInt(v.trim().slice(1), 16); return [(n >> 16) / 255, (n >> 8 & 255) / 255, (n & 255) / 255]; };
      line = s.getPropertyValue("--fg").trim(); acc = s.getPropertyValue("--ac").trim();
      mu = rgb(s.getPropertyValue("--mu"));
      for (let c = 0; c < PAL; c++) pal.set(rgb(s.getPropertyValue(`--atlas-${c + 1}`)), c * 3);
    };
    colours();
    const recolour = () => { colours(); dirty = true; };
    new MutationObserver(recolour).observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    matchMedia("(prefers-color-scheme: dark)").addEventListener("change", recolour);

    // ---- the camera: it orbits a target point; zoom and the target ease toward where they're sent ----
    let ry = 0.6, rx = -0.28, cy = 1, sy = 0, cx = 1, sx = 0, w = 0, h = 0, base = 1;
    let z = 1, tz = 1;
    const tgt = [0, 0, 0], tt = [0, 0, 0];
    // a step across the screen (in map units) as a step through the map, at the target's depth
    const toWorld = (du, dv) => {
      const Z0 = -dv * sx;
      return [du * cy - Z0 * sy, dv * cx, du * sy + Z0 * cy];
    };
    const move = (du, dv) => {
      const d = toWorld(du, dv);
      for (let j = 0; j < 3; j++) tt[j] = Math.max(-1.2, Math.min(1.2, tt[j] + d[j]));
      if (still) tgt.splice(0, 3, ...tt);
    };
    // fly-to: eased in log zoom, rising out a little on the way when the trip is long
    let flight = null, spin = null;
    const land = () => { if (flight) { flight = null; tz = z; tt.splice(0, 3, ...tgt); } spin = null; };
    const fly = (nz, nt) => {
      spin = null;
      if (still) { tz = z = nz; tt.splice(0, 3, ...nt); tgt.splice(0, 3, ...nt); dirty = true; return; }
      const d = Math.hypot(nt[0] - tgt[0], nt[1] - tgt[1], nt[2] - tgt[2]);
      flight = { t0: performance.now(), a: tgt.slice(), b: nt.slice(), l0: Math.log2(z), l1: Math.log2(nz),
        dur: 650 + Math.min(650, d * 900), bump: Math.min(1.6, d * Math.min(z, nz) * 1.1) };
      tz = nz; tt.splice(0, 3, ...nt); dirty = true;
    };
    const zoomAt = (x, y, f) => {
      land();
      const nz = Math.max(1, Math.min(24, tz * f)), S = base * tz;
      // keep the spot under the pointer where it is
      const k = 1 - tz / nz;
      tz = nz;
      if (tz === 1) tt.fill(0); else move(((x - w / 2) / S) * k, (-(y - h / 2) / S) * k);
      if (still) { z = tz; tgt.splice(0, 3, ...tt); }
      unaim();
    };
    const reset = () => fly(1, [0, 0, 0]);
    // send the camera to the dots: centred on the centre or their median, sized to the nearer 80%
    // of them so a stray dot far off does not pull the view wide
    const fit = () => {
      const pts = center ? [...nbrs, ...lnks, { p: center }] : hits;
      if (!pts.length) return;
      const med = center || [0, 1, 2].map((j) => { const v = pts.map((h) => h.p[j]).sort((a, b) => a - b); return v[v.length >> 1]; });
      const ds = pts.map((h) => Math.hypot(h.p[0] - med[0], h.p[1] - med[1], h.p[2] - med[2])).sort((a, b) => a - b);
      const r = Math.max(0.05 * reach, ds[Math.min(ds.length - 1, Math.floor(ds.length * (center ? 0.6 : 0.8)))]);
      fly(Math.max(1, Math.min(24, (0.9 * reach) / r)), med.map((v) => Math.max(-1.2, Math.min(1.2, v))));
    };

    // ---- the GPU side: positions and regions go up once; each frame only the camera changes ----
    const shader = (type, src) => { const s = gl.createShader(type); gl.shaderSource(s, src); gl.compileShader(s); return s; };
    const prog = gl.createProgram();
    gl.attachShader(prog, shader(gl.VERTEX_SHADER, `
      attribute vec3 p; attribute float r; attribute float den; uniform float fade, cov;
      uniform vec4 rot; uniform vec3 tgt; uniform vec2 view; uniform float S, size, focus;
      uniform vec2 wgt; uniform vec3 pal[8]; uniform vec3 mu; uniform float dim;
      varying vec4 col;
      void main() {
        vec3 q = p - tgt;
        float X = q.x * rot.x + q.z * rot.y, Z0 = -q.x * rot.y + q.z * rot.x;
        float Y = q.y * rot.z - Z0 * rot.w, Z = q.y * rot.w + Z0 * rot.z, k = 1.0 / (1.0 + Z * 0.25);
        vec2 s = floor(vec2(X, Y) * k * S) + 0.5 * mod(size, 2.0);   // whole pixels: square, crisp points
        gl_Position = vec4(s / (view * 0.5), 0.0, 1.0);
        gl_PointSize = size;
        bool lit = focus < 0.0 || abs(r - focus) < 0.5;
        int ri = int(mod(r, 8.0));
        vec3 c = mu;
        for (int i = 0; i < 8; i++) if (i == ri) c = pal[i];
        // crowded ground draws each point fainter, sparse ground a little stronger: structure, not a wash
        float a = (Z > 0.0 ? wgt.x : wgt.y) * clamp(pow(max(den, 0.05), -0.8), 0.06, 1.8) * fade * cov;
        if (!lit) { c = mu; a *= 0.3; }
        c = mix(c, mu, 1.0 - dim); a *= dim;
        col = vec4(c * a, a);
      }`));
    gl.attachShader(prog, shader(gl.FRAGMENT_SHADER, `precision mediump float; varying vec4 col; void main() { gl_FragColor = col; }`));
    gl.linkProgram(prog); gl.useProgram(prog);
    const U = {}; for (const n of ["rot", "tgt", "view", "S", "size", "focus", "wgt", "pal", "mu", "dim", "fade", "cov"]) U[n] = gl.getUniformLocation(prog, n);
    const attr = (name, data, n) => {
      const b = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, b); gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
      const l = gl.getAttribLocation(prog, name); gl.enableVertexAttribArray(l); gl.vertexAttribPointer(l, n, gl.FLOAT, false, 0, 0);
      return b;
    };
    const bP = attr("p", P, 3), bR = attr("r", Float32Array.from(REG), 1);
    // local density: points per cell of a coarse grid, against the mean of occupied cells
    const G = 32, DEN = new Float32Array(cap).fill(1); let gridC = null, gridMean = 1;
    const cell = (o) => { const f = (v) => Math.max(0, Math.min(G - 1, Math.floor((v + 1) * 0.5 * G))); return (f(P[o]) * G + f(P[o + 1])) * G + f(P[o + 2]); };
    const bD = attr("den", DEN, 1);
    const regrid = (n) => {
      gridC = new Uint32Array(G * G * G); for (let i = 0; i < n; i++) gridC[cell(i * 3)]++;
      let occ = 0; for (const c of gridC) if (c) occ++; gridMean = n / Math.max(1, occ);
    };
    const density = (a, b) => {
      if (!gridC || b <= a) return;
      for (let i = a; i < b; i++) DEN[i] = gridC[cell(i * 3)] / gridMean;
      gl.bindBuffer(gl.ARRAY_BUFFER, bD); gl.bufferSubData(gl.ARRAY_BUFFER, a * 4, DEN.subarray(a, b));
    };
    regrid(got); density(0, got);
    let census = got;
    // the rest of the overview, block by block, with a quiet progress note until it is all in
    const showProg = () => { const pc = Math.round((100 * got) / m); loadNote.classList.toggle("done", got >= m); loadNote.style.setProperty("--p", pc); loadNote.textContent = `loading map ${pc}%`; };
    showProg();
    if (reader) (async () => {
      try {
        while (got < m) {
          const blocks = await pump();
          if (!blocks.length) break;
          // everything this read brought, as one upload
          const a = blocks[0][0], k = got - a;
          gl.bindBuffer(gl.ARRAY_BUFFER, bP); gl.bufferSubData(gl.ARRAY_BUFFER, a * 12, P.subarray(a * 3, (a + k) * 3));
          gl.bindBuffer(gl.ARRAY_BUFFER, bR); gl.bufferSubData(gl.ARRAY_BUFFER, a * 4, Float32Array.from(REG.subarray(a, a + k)));
          // the census of where points crowd is retaken as the sample doubles, so density stays fair
          if (got >= census * 2) { regrid(got); density(0, got); census = got; } else density(a, a + k);
          budget = Math.max(budget, got); projected = -1; dirty = true; showProg();
        }
      } catch {}
      // the whole overview is in: a finer census of where points crowd
      regrid(got); density(0, got); for (let s = 0; s < SLOTS; s++) if (slots[s].n) density(m + s * LEAF, m + s * LEAF + slots[s].n);
      loadNote.classList.add("done"); dirty = true;
    })();
    // ---- detail tiles: when zoomed in, the tiles near the view are fetched into free slots ----
    if (meta.tiles) fetch("/api/atlas/tiles" + v).then((r) => r.json()).then((t) => { tiles = t; dirty = true; }).catch(() => {});
    let inflight = 0, wantKey = "", nearSlots = [];
    // what a pointer can pick: a 250k sample of the overview (plenty at a glance), and once zoomed,
    // the dozen loaded tiles nearest the view, where the detail is
    const PICK = 250000;
    const pickRanges = () => {
      const r = [[0, Math.min(got, budget, PICK)]];
      if (z >= DETAIL) for (const s of nearSlots) if (slots[s].n) r.push([m + s * LEAF, m + s * LEAF + slots[s].n]);
      return r;
    };
    const loadTile = (t, s) => {
      const sl = slots[s]; sl.t = t; sl.n = 0; inflight++;
      fetch(`/api/atlas/tile${v}&t=${t}`).then((r) => r.arrayBuffer()).then((b) => {
        if (sl.t !== t) return;
        const n0 = b.byteLength / 12, n = Math.min(n0, LEAF), a = m + s * LEAF;
        ids.set(new Uint32Array(b, 0, n), a);
        const raw = new Uint16Array(b, n0 * 4, n0 * 3), q = new Float32Array(n * 3);
        for (let i = 0; i < n * 3; i++) q[i] = raw[i] / 32767.5 - 1;
        P.set(q, a * 3); const rg = new Uint8Array(b, n0 * 10, n); REG.set(rg, a);
        gl.bindBuffer(gl.ARRAY_BUFFER, bP); gl.bufferSubData(gl.ARRAY_BUFFER, a * 12, q);
        gl.bindBuffer(gl.ARRAY_BUFFER, bR); gl.bufferSubData(gl.ARRAY_BUFFER, a * 4, Float32Array.from(rg));
        sl.n = n; sl.at = performance.now(); density(a, a + n); projected = -1; dirty = true; wantKey = "";
      }).catch(() => { if (sl.t === t) sl.t = -1; }).finally(() => { inflight--; dirty = true; });
    };
    const wantTiles = () => {
      if (!tiles.length || z < DETAIL) return;
      const r = (1.15 * Math.min(w, h)) / (base * z), key = [tgt.map((x) => x.toFixed(3)), r.toFixed(3)].join();
      if (key === wantKey && !inflight) return;
      // tiles whose cube comes within r of the view's centre, nearest first
      const near = [];
      tiles.forEach(([x, y, zz, e], t) => {
        let d = 0;
        for (const [c, lo] of [[tgt[0], x], [tgt[1], y], [tgt[2], zz]]) { const q = Math.max(lo - c, 0, c - lo - e); d += q * q; }
        if (d < r * r) near.push([d, t]);
      });
      near.sort((a, b) => a[0] - b[0]);
      const want = new Set(near.slice(0, SLOTS).map((x) => x[1]));
      wantKey = key;
      const now = frames;
      const order = near.slice(0, 12).map((x) => x[1]);
      nearSlots = order.map((t) => slots.findIndex((sl) => sl.t === t)).filter((s) => s >= 0);
      for (const sl of slots) if (want.has(sl.t)) { sl.used = now; want.delete(sl.t); }
      for (const t of want) {
        if (inflight >= 4) { wantKey = ""; break; }
        // the free slot, or the one least recently wanted
        let s = slots.findIndex((sl) => sl.t < 0);
        if (s < 0) { s = 0; for (let i = 1; i < SLOTS; i++) if (slots[i].used < slots[s].used) s = i; if (slots[s].used === now) break; }
        slots[s].used = now; loadTile(t, s);
      }
    };
    gl.enable(gl.BLEND); gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    // the CPU knows where points are on screen only when it needs to: picking, the marker
    let projected = -1, frames = 0;
    const projectAll = () => {
      if (projected === frames) return; projected = frames;
      const hw = w / 2, hh = h / 2, S = base * z, t0 = tgt[0], t1 = tgt[1], t2 = tgt[2];
      for (const [i0, i1] of pickRanges()) for (let i = i0, o = i0 * 3; i < i1; i++, o += 3) {
        const x = P[o] - t0, y = P[o + 1] - t1, zz = P[o + 2] - t2;
        const X = x * cy + zz * sy, Z0 = -x * sy + zz * cy, Z = y * sx + Z0 * cx, k = 1 / (1 + Z * 0.25);
        SX[i] = hw + X * k * S; SY[i] = hh - (y * cx - Z0 * sx) * k * S; SZ[i] = Z;
      }
    };
    // the points near the marker, found again only when the marker is sent somewhere new
    const zoomBox = el("div", "atlas-zoom");
    const btn = (parent, text, label, fn) => { const b = el("button", "", parent); b.type = "button"; b.textContent = text; b.setAttribute("aria-label", label); b.addEventListener("click", fn); return b; };
    btn(zoomBox, "+", "Zoom in", () => zoomAt(w / 2, h / 2, 2));
    btn(zoomBox, "−", "Zoom out", () => zoomAt(w / 2, h / 2, 0.5));
    const resetBtn = btn(zoomBox, "reset", "Show the whole map", reset);

    const project = (x, y, zz) => {
      x -= tgt[0]; y -= tgt[1]; zz -= tgt[2];
      const X = x * cy + zz * sy, Z0 = -x * sy + zz * cy, Y = y * cx - Z0 * sx, Z = y * sx + Z0 * cx, k = 1 / (1 + Z * 0.25), S = base * z;
      return [w / 2 + X * k * S, h / 2 - Y * k * S, Z];
    };
    const put = (e, x, y, shift) => { e.style.transform = `translate(${Math.round(x)}px,${Math.round(y)}px) translate(${shift})`; };
    let last = 0, drag = null, seen = true, near = null, ema = 0, turnK = 1;
    const frame = (now) => {
      requestAnimationFrame(frame);
      if (!benching && (!seen || document.hidden)) return;
      const moving = !!flight || !!spin || Math.abs(tz - z) > 0.002 * tz || tt.some((v, j) => Math.abs(v - tgt[j]) > 0.0005 / tz);
      const zoomed = tz > 1.001;
      // hold still while a point is being read, a region is focused, or the map is zoomed
      const turning = !lit && !still && !drag && aim < 0 && focus < 0 && !zoomed && !hold;
      const gliding = cur && target && Math.abs(cur[0] - target.p[0]) + Math.abs(cur[1] - target.p[1]) + Math.abs(cur[2] - target.p[2]) > 1e-4;
      const nw = atlas.clientWidth, nh = atlas.clientHeight;
      // a still map is not drawn again until something changes
      if (!drag && !pinch && !moving && !turning && !gliding && !dirty && nw === w && nh === h) return;
      // the slow turn needs no more than 30 frames a second; dragging and zooming get every frame
      if (!drag && !pinch && !moving && !dirty && now - last < 32) return;
      dirty = false; frames++;
      const dt = Math.min(100, now - last); last = now;
      // frames that come back to back say how the GPU keeps up: draw a smaller sample when they run
      // slow, grow back when there is room, and draw everything once the map comes to rest
      const busy = drag || pinch || moving;   // the idle turn runs at 30fps on purpose: not a signal
      if (busy && dt < 100 && !benching) {
        ema = ema ? ema * 0.85 + dt * 0.15 : dt;
        if (ema > 24 && budget > 200000) budget = Math.max(200000, Math.floor(budget * 0.85));
        else if (ema < 15 && budget < got) budget = Math.min(got, Math.ceil(budget * 1.1));
      } else if (!busy && budget < got) { budget = got; dirty = true; }
      if (nw !== w || nh !== h) {
        w = nw; h = nh; cv.width = top.width = w; cv.height = top.height = h; hud = null;   // one canvas pixel per CSS pixel
        gl.viewport(0, 0, w, h);
        // fill the height; the near side swells with perspective, so leave it room
        base = Math.min(w * 0.5, h * 0.58) / reach;
      }
      // a released drag keeps going and slows; wheel and buttons ease in log zoom at any frame rate
      if (spin) {
        const s = Math.min(dt, 50);
        if (spin.pu !== undefined) move(spin.pu * s, spin.pv * s);
        else { ry += spin.vry * s; rx = Math.max(-1.5, Math.min(1.5, rx + spin.vrx * s)); }
        const k = Math.exp(-s / 280); for (const key in spin) spin[key] *= k;
        if (Object.values(spin).every((v) => Math.abs(v) < 3e-5)) spin = null;
      }
      if (flight) {
        const t = Math.min(1, (now - flight.t0) / flight.dur), e = t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2;
        z = Math.max(0.8, Math.pow(2, flight.l0 + (flight.l1 - flight.l0) * e - flight.bump * Math.sin(Math.PI * e)));
        for (let j = 0; j < 3; j++) tgt[j] = flight.a[j] + (flight.b[j] - flight.a[j]) * e;
        if (t >= 1) { flight = null; z = tz; tgt.splice(0, 3, ...tt); }
      } else if (moving) { const e = 1 - Math.exp(-dt / 75); z *= Math.pow(tz / z, e); for (let j = 0; j < 3; j++) tgt[j] += (tt[j] - tgt[j]) * e; }
      else { z = tz; tgt.splice(0, 3, ...tt); }
      atlas.classList.toggle("zoomed", zoomed); resetBtn.hidden = !zoomed;
      // the turn stops while a preview is open and eases back in after
      if (turning) { turnK = Math.min(1, turnK + dt / 1200); ry += dt * 0.00013 * turnK * turnK; } else turnK = 0;
      cy = Math.cos(ry); sy = Math.sin(ry); cx = Math.cos(rx); sx = Math.sin(rx);
      if (gliding) for (let j = 0; j < 3; j++) cur[j] += (target.p[j] - cur[j]) * 0.12;

      // points grow as the map is zoomed, so they stay big enough to point at; spread apart,
      // each weighs more, so the ground keeps its colour
      // size grows smoothly: whole pixels for crisp squares, with the fraction carried as coverage
      const sz = Math.min(7, 1 + Math.max(0, Math.log2(z)) * 1.25), d = Math.floor(sz), boost = Math.min(2.2, Math.sqrt(z));
      gl.clearColor(0, 0, 0, 0); gl.clear(gl.COLOR_BUFFER_BIT);
      gl.uniform4f(U.rot, cy, sy, cx, sx); gl.uniform3f(U.tgt, tgt[0], tgt[1], tgt[2]);
      gl.uniform2f(U.view, w, h); gl.uniform1f(U.S, base * z); gl.uniform1f(U.size, d);
      gl.uniform1f(U.focus, focus); 
      // aim for the same ink per pixel at any zoom: about how many points land in view, times their area
      const rr0 = ranges(), ovN = rr0[0][1] - rr0[0][0], tileN = rr0.slice(1).reduce((s, [a, b]) => s + b - a, 0);
      // a tile counts by the share of it inside the view's column
      const rv = (0.5 * Math.hypot(w, h)) / (base * z);
      let tileVis = 0;
      if (z >= DETAIL) for (let s = 0; s < SLOTS; s++) {
        const sl = slots[s]; if (!sl.n || !tiles[sl.t]) continue;
        const [x0, y0, z0, e] = tiles[sl.t]; let dd = 0;
        for (const [c, lo] of [[tgt[0], x0], [tgt[1], y0], [tgt[2], z0]]) { const q = Math.max(lo - c, 0, c - lo - e); dd += q * q; }
        if (dd < rv * rv) tileVis += sl.n * Math.min(1, (2 * rv / e) ** 2);
      }
      // while the overview streams in, size and ink are set for the whole of it, so the
      // cloud fills in without the early points shrinking and dimming as more arrive
      const vis = (got < m ? Math.max(ovN, Math.min(m, budget)) : ovN) / Math.max(1, z ** 1.7) + tileVis;
      // where the view is still crowded, points stay small enough to sit side by side
      const dv = Math.max(Math.min(d, z >= 8 ? 3 : 1), Math.min(d, Math.floor(Math.sqrt((0.45 * w * h) / Math.max(1, vis)))));
      if (dv !== d) gl.uniform1f(U.size, dv);
      const ink = Math.min(0.9, ((lit ? 0.16 : 0.07) * w * h) / Math.max(1, vis * dv * dv));   // a lit map is dimmed after: start it stronger
      // far in, few points are left in view: each should read as a clear dot
      const deep = Math.max(0, Math.min(1, (z - 6) / 12)), inkD = Math.max(ink, deep * (lit ? 0.25 : 0.15));
      gl.uniform2f(U.wgt, inkD, Math.min(0.95, inkD * 2.1));
      gl.uniform3fv(U.pal, pal); gl.uniform3fv(U.mu, mu); gl.uniform1f(U.dim, lit ? 0.32 : 1);
      gl.uniform1f(U.cov, 1);
      // the overview, then each tile, fading in as it lands and as the map is zoomed past DETAIL
      const rr = ranges(), zf = Math.max(0, Math.min(1, (z - DETAIL) / (DETAIL * 0.6)));
      // settled overview points in one draw, then each new block as it fades in
      const FADE = still ? 1 : 700, end = rr[0][1];
      while (fresh.length && fresh[0][2] && now - fresh[0][2] >= FADE) fresh.shift();
      const settled = Math.min(end, fresh.length ? fresh[0][0] : end);
      gl.uniform1f(U.fade, 1); gl.drawArrays(gl.POINTS, 0, settled);
      for (const b of fresh) {
        if (b[0] >= end) break;
        if (!b[2]) b[2] = now;
        const f = Math.min(1, (now - b[2]) / FADE);
        gl.uniform1f(U.fade, f * f * (3 - 2 * f)); gl.drawArrays(gl.POINTS, b[0], Math.min(b[1], end - b[0]));
        dirty = true;
      }
      for (let s = 0; s < SLOTS; s++) {
        const sl = slots[s]; if (!sl.n || z < DETAIL) continue;
        const f = zf * Math.min(1, (now - (sl.at || 0)) / 450); if (f < 1) dirty = true;
        gl.uniform1f(U.fade, f); gl.drawArrays(gl.POINTS, m + s * LEAF, sl.n);
      }
      wantTiles();

      // by hand, on top: the marker's neighbourhood, the point under the pointer and its connections;
      // not amber: the marker is the only flame
      g.clearRect(0, 0, w, h);
      g.fillStyle = line; g.strokeStyle = line; g.lineWidth = 1;
      const sq = (x, y, s) => g.fillRect(Math.round(x) - (s >> 1), Math.round(y) - (s >> 1), s, s);
      // the marker's nearest articles in meaning, connected to it like a pointed-at point's
      if (cur && target && target.near) {
        const a = project(...cur);
        const ends = target.near.map((p) => project(...p));
        ends.forEach((q, j) => {
          g.globalAlpha = 0.4 - j * 0.02;
          g.beginPath(); g.moveTo(a[0] + 0.5, a[1] + 0.5); g.lineTo(q[0] + 0.5, q[1] + 0.5); g.stroke();
        });
        g.globalAlpha = 0.8;
        for (const q of ends) sq(q[0], q[1], d + 2);
        g.globalAlpha = 1;
      }
      if (aim >= 0) {
        const o = aim * 3, a = project(P[o], P[o + 1], P[o + 2]);
        SX[aim] = a[0]; SY[aim] = a[1];
        if (!peek.hidden) placePeek(a[0], a[1]);
        const ends = near ? near.map((p) => project(...p)) : [];
        ends.forEach((q, j) => {
          g.globalAlpha = 0.55 - j * 0.03;
          g.beginPath(); g.moveTo(a[0] + 0.5, a[1] + 0.5); g.lineTo(q[0] + 0.5, q[1] + 0.5); g.stroke();
        });
        g.globalAlpha = 1;
        for (const q of ends) sq(q[0], q[1], d + 2);
        sq(a[0], a[1], d + 4);
      }
      // the dot sets: lines from the centre, neighbours faint, links hollow, hits lit; the one
      // being pointed at (here or in a list) ringed and named
      if (lit) {
        const at = (t) => { const q = project(...t.p); t.x = q[0]; t.y = q[1]; t.z = q[2]; };
        nbrs.forEach(at); lnks.forEach(at); hits.forEach(at);
        if (center) {
          const c = project(...center);
          g.lineWidth = 1;
          g.strokeStyle = acc; g.globalAlpha = 0.35;
          for (const t of nbrs) { g.beginPath(); g.moveTo(c[0] + 0.5, c[1] + 0.5); g.lineTo(t.x + 0.5, t.y + 0.5); g.stroke(); }
          g.strokeStyle = line; g.globalAlpha = 0.22;
          for (const t of lnks) { g.beginPath(); g.moveTo(c[0] + 0.5, c[1] + 0.5); g.lineTo(t.x + 0.5, t.y + 0.5); g.stroke(); }
        }
        g.fillStyle = acc; g.globalAlpha = center ? 0.8 : 0.55;
        for (const t of nbrs) sq(t.x, t.y, Math.max(3, d + (center ? 2 : 1)));
        g.strokeStyle = line; g.globalAlpha = 0.75;
        for (const t of lnks) { const s = d + 3, o = s >> 1; g.strokeRect(Math.round(t.x) - o + 0.5, Math.round(t.y) - o + 0.5, s - 1, s - 1); }
        g.globalAlpha = 1; g.fillStyle = acc; g.strokeStyle = acc;
        hits.forEach((t) => { if (t !== ring) sq(t.x, t.y, d + 3); });
        if (ring) {
          const t = ring, s = d + 5, o = (s >> 1) + 5;
          sq(t.x, t.y, s);
          g.lineWidth = 1.5; g.strokeRect(Math.round(t.x) - o + 0.5, Math.round(t.y) - o + 0.5, 2 * o, 2 * o); g.lineWidth = 1;
          put(htag, t.x, t.y, t.x > w * 0.6 ? "calc(-100% - 14px),-50%" : "14px,-50%");
        }
        g.fillStyle = line; g.strokeStyle = line;
      }
      if (!sized) { for (const l of labels) { l.w = l.e.offsetWidth + 6; l.h = l.e.offsetHeight + 4; } sized = true; }
      // names keep off the title, the footer and the buttons
      if (!hud) {
        const ar = atlas.getBoundingClientRect(); hud = [];
        const box = (r, px, py) => { if (r.width) hud.push([r.left - ar.left - px, r.top - ar.top - py, r.right - ar.left + px, r.bottom - ar.top + py]); };
        const t = atlas.parentElement?.querySelector(".display");
        if (t) { const rg = document.createRange(); rg.selectNodeContents(t); box(rg.getBoundingClientRect(), 18, 12); }
        for (const e of atlas.parentElement?.querySelector(".atlas-foot")?.children || []) box(e.getBoundingClientRect(), 8, 6);
        for (const e of [zoomBox, closeBtn]) if (e) box(e.getBoundingClientRect(), 8, 6);
      }
      const down = hud.slice();
      htags.forEach((e, k) => {
        const t = hits[k];
        if (!e.w) { e.w = e.offsetWidth + 4; e.h = e.offsetHeight + 4; }
        const right = t.x > w * 0.6, x0 = right ? t.x - 10 - e.w : t.x + 8, y0 = t.y - e.h / 2;
        const ok = t !== ring && t.z > -2.5 && x0 > 4 && y0 > 4 && x0 + e.w < w - 4 && y0 + e.h < h - 4
          && !down.some((b) => x0 < b[2] && x0 + e.w > b[0] && y0 < b[3] && y0 + e.h > b[1]);
        e.classList.toggle("off", !ok);
        if (ok) { down.push([x0, y0, x0 + e.w, y0 + e.h]); put(e, t.x, t.y, right ? "calc(-100% - 8px),-50%" : "8px,-50%"); }
      });
      // each level of names comes in over a stretch of zoom (full at 1x, 2.2x, 5x, 10x, 17x) and
      // stays, faded, while the next comes in under it. the strongest and biggest are laid down
      // first; a name that would overlap one already down waits; a view holds ~20 at most
      const lz = Math.log2(z), cand = [], LZ = [0, 1.14, 2.32, 3.32, 4.09];
      const sm = (e0, e1, x) => { const t = Math.max(0, Math.min(1, (x - e0) / (e1 - e0))); return t * t * (3 - 2 * t); };
      for (const l of labels) {
        let a = 1;
        if (!lit) {
          const lv = Math.min(l.level, 4), z0 = LZ[lv];
          a = lv === 0 ? 1 : sm(z0 - 0.85, z0, lz);
          if (lv < 4) { const out = sm(LZ[lv + 1] - 0.3, LZ[lv + 1] + 0.7, lz); a *= 1 - 0.62 * out; l.parent = out > 0.3; } else l.parent = false;
        }
        l.a = a;
        if (a < 0.06) continue;
        // a parent fading back keeps its place among its children, so the nesting stays readable
        l.q = project(...l.p); l.pri = a * Math.log2(l.size + 2) + (l.parent ? 4 : 0) + (a > 0.9 ? l.level * 1.5 : 0);
        cand.push(l);
      }
      cand.sort((p, q) => q.pri - p.pri);
      const on = new Set(), most = small ? (z >= 9 ? 6 : 10) : z >= 9 ? 14 : 22;
      for (const l of cand) {
        if (on.size >= most) break;
        const q = l.q, x0 = q[0] - l.w / 2, y0 = q[1] - l.h / 2;
        if (!(q[2] > -2.5 && x0 > 4 && y0 > 4 && x0 + l.w < w - 4 && y0 + l.h < h - 4)) continue;
        if (down.some((b) => x0 < b[2] && x0 + l.w > b[0] && y0 < b[3] && y0 + l.h > b[1])) continue;
        down.push([x0 - 6, y0 - 3, x0 + l.w + 6, y0 + l.h + 3]); put(l.e, q[0], q[1], "-50%,-50%"); on.add(l);
      }
      for (const l of labels) {
        if (!on.has(l)) { if (!l.off) { l.e.classList.add("off"); l.off = true; } continue; }
        if (l.off) { l.e.classList.remove("off"); l.off = false; }
        let op = l.a;
        if (l.level === 0 && !lit) op *= focus >= 0 && focus !== l.rank ? 0.35 : l.q[2] > 0.25 && !zoomed ? 0.35 : 1;
        const s = op.toFixed(2); if (l.op !== s) { l.e.style.opacity = s; l.op = s; }
      }
      // far in, the most linked-to articles among the points carry their titles
      const pt = lit ? 0 : Math.max(0, Math.min(1, (z - 8) / 5));
      let nt = 0;
      if (pt > 0 && meta.tiles) {
        const cands = [];
        for (const s of nearSlots) {
          const sl = slots[s]; if (!sl.n) continue;
          const names = tileNames.get(sl.t);
          if (names === undefined) { tileNames.set(sl.t, null); fetch(`/api/atlas/tile-names${v}&t=${sl.t}`).then((r) => (r.ok ? r.json() : [])).then((n) => { tileNames.set(sl.t, n); dirty = true; }).catch(() => {}); continue; }
          if (names) names.forEach(([k, title], r) => { if (k < sl.n) cands.push([r, m + s * LEAF + k, title]); });
        }
        cands.sort((p, q) => p[0] - q[0]);
        for (const [, i, title] of cands) {
          if (nt >= (small ? 5 : 12)) break;
          const o = i * 3, q = project(P[o], P[o + 1], P[o + 2]);
          if (q[2] < -2.5 || q[0] < 10 || q[1] < 10 || q[0] > w - 10 || q[1] > h - 10) continue;
          const e = ptPool[nt] || (ptPool[nt] = el("span", "atlas-ptitle"));
          if (e.textContent !== title) { e.textContent = title; e._w = e.offsetWidth + 8; e._h = e.offsetHeight + 4; }
          const x0 = q[0] + 5, y0 = q[1] - e._h / 2;
          if (x0 + e._w > w - 4 || down.some((b) => x0 < b[2] && x0 + e._w > b[0] && y0 < b[3] && y0 + e._h > b[1])) continue;
          down.push([x0 - 4, y0 - 2, x0 + e._w + 4, y0 + e._h + 2]); put(e, q[0], q[1], "7px,-50%");
          e.style.opacity = pt.toFixed(2); e.hidden = false; nt++;
        }
      }
      for (let k = nt; k < ptPool.length; k++) ptPool[k].hidden = true;
      if (cur) {
        const q = project(...cur);
        put(flame, q[0], q[1], "-50%,-50%");
        put(tag, q[0], q[1], q[0] > w * 0.6 ? "calc(-100% - 10px),-50%" : "10px,-50%");
      }
      // anything another module lays on top (walk mode, the reading trail)
      if (o.overlay) { g.globalAlpha = 1; o.overlay(g, project, d, w, h); g.globalAlpha = 1; g.fillStyle = line; g.strokeStyle = line; }
    };
    // ---- the dot under the pointer, or the hit a list points at ----
    let ring = null;
    const htag = el("a", "atlas-tag"); htag.hidden = true;
    // a dot opened: another module (walk mode) may take it instead of the page following it
    const go = (t) => { if (!o.onPick || !o.onPick(t)) location.href = t.href; };
    htag.addEventListener("click", (e) => { if (ring && o.onPick && o.onPick(ring)) e.preventDefault(); });
    const lightHit = (t) => {
      if (t === ring) return;
      ring = t; dirty = true;
      htag.hidden = !t;
      if (t) { htag.textContent = t.title; htag.href = t.href; }
      if (o.onHover) o.onHover(t ? hits.indexOf(t) : -1);
    };
    const hitAt = (e) => {
      const [x, y] = local(e);
      let best = null, bd = 12 * 12;
      for (const set of [nbrs, lnks, hits]) for (const t of set) {   // hits last, so they win ties
        if (t.x === undefined || !t.href) continue;
        const dd = (t.x - x) ** 2 + (t.y - y) ** 2;
        if (dd <= bd) { bd = dd; best = t; }
      }
      return best;
    };
    // narrow screens: a compact map is a strip; a tap opens it full height
    const narrow = matchMedia("(max-width: 899px)");
    const ringed = () => atlas.classList.contains("ringed");
    // the open map covers the whole screen; the page underneath is pinned where it was
    let scrollY0 = 0;
    const expand = () => {
      scrollY0 = scrollY;
      document.body.style.top = -scrollY0 + "px";
      document.body.classList.add("map-open");
      atlas.classList.add("open");
      history.pushState({ ...(history.state || {}), mapOpen: true }, "");
      dirty = true;
    };
    const collapse = () => {
      atlas.classList.remove("open");
      document.body.classList.remove("map-open");
      document.body.style.top = "";
      scrollTo(0, scrollY0);
      unaim(); lightHit(null); fit();
    };
    const shut = () => !!o.compact && narrow.matches && !atlas.classList.contains("open");
    let closeBtn = null;
    if (o.compact) {
      closeBtn = el("button", "satlas-close"); closeBtn.type = "button"; closeBtn.textContent = "close ×";
      closeBtn.setAttribute("aria-label", "Close the map");
      closeBtn.addEventListener("click", (e) => { e.stopPropagation(); if (history.state?.mapOpen) history.back(); else collapse(); });
      // Back closes the open map too: opening pushes a history entry
      addEventListener("popstate", () => { if (atlas.classList.contains("open")) collapse(); });
    }
    new IntersectionObserver((es) => { seen = es[0].isIntersecting; }).observe(atlas);
    requestAnimationFrame(frame);

    // ---- pointing at points: a preview of the article before the click ----
    let aim = -1, peekCtl = null;
    const peeks = new Map();
    const local = (e) => { const r = atlas.getBoundingClientRect(); return [e.clientX - r.left, e.clientY - r.top]; };
    const nearest = (e) => {
      projectAll();
      const [x, y] = local(e);
      const r = 14 + 2 * Math.min(6, Math.log2(z) * 1.2);
      let best = -1, bd = r * r;
      for (const [i0, i1] of pickRanges()) for (let i = i0; i < i1; i++) {   // the drawn points near enough to matter; titles for most arrive with the preview
        const dd = (SX[i] - x) ** 2 + (SY[i] - y) ** 2 + (SZ[i] > 0 ? 40 : 0);   // prefer the near side
        if (dd < bd) { bd = dd; best = i; }
      }
      return best;
    };
    const idle = window.requestIdleCallback ? (f) => requestIdleCallback(f, { timeout: 120 }) : (f) => setTimeout(f, 16);
    const unaim = () => { clearTimeout(dwellT); dirty = true; aim = -1; near = null; if (peekCtl) peekCtl.abort(); peek.hidden = true; atlas.classList.remove("aim"); };
    const node = (t, text) => { const e = document.createElement(t); e.textContent = text; return e; };
    const show = (i, tap, wait) => {
      const [src, title] = titles[i] || ["", "…"], p = peeks.get(ids[i]);
      const head = node("b", p ? p.title : title);
      if (!p && title === "…") { head.textContent = ""; head.className = "lp-bar"; }   // title not loaded yet: a bar, not an ellipsis
      peek.replaceChildren(head, node("i", p ? p.source : src));
      if (p && p.lead) peek.append(node("span", p.lead));
      else if (!p && wait) peek.append(waitBars());
      near = p && p.near && p.near.length ? p.near : null; dirty = true;
      peek.href = "/atlas/open?id=" + ids[i]; peek.classList.toggle("tap", tap); peek.hidden = false;
      peek._w = peek.offsetWidth; peek._h = peek.offsetHeight;
      placePeek(SX[i], SY[i]);
    };
    // beside the point, flipped to stay inside the map; moved each frame as the point moves
    const placePeek = (px, py) => {
      const pw = peek._w || 0, ph = peek._h || 0;
      const x = px + 16 + pw > w ? px - 16 - pw : px + 16, y = Math.min(h - ph - 8, Math.max(8, py - 14));
      const t = `translate(${Math.round(Math.max(8, x))}px,${Math.round(y)}px)`;
      if (peek._t !== t) { peek.style.transform = t; peek._t = t; }
    };
    // when the browser is idle, fetch previews for the few points around the open one
    const prefetch = (i) => idle(() => {
      if (aim !== i) return;
      projectAll();
      const x = SX[i], y = SY[i], c = [];
      for (const [a0, a1] of pickRanges()) for (let k = a0; k < a1; k++) {
        const dd = (SX[k] - x) ** 2 + (SY[k] - y) ** 2;
        if (k !== i && dd < 6400 && SZ[k] > -2.5) c.push([dd, k]);
      }
      c.sort((p, q) => p[0] - q[0]);
      const todo = c.slice(0, 4).map((v) => ids[v[1]]).filter((id) => !peeks.has(id));
      (async () => { for (const id of todo) { if (aim !== i || peekBusy) return; try { const p = await fetch("/api/atlas/peek?id=" + id).then((r) => (r.ok ? r.json() : null)); if (p) peeks.set(id, p); } catch {} } })();
    });
    let peekBusy = false;
    const point = (i, tap) => {
      if (i === aim) return;
      unaim();
      if (i < 0 || (i < T && !titles[i])) return;
      aim = i; dirty = true; atlas.classList.add("aim");
      const id = ids[i];
      show(i, tap, !peeks.has(id));                 // title and source at once, from the loaded titles
      if (peeks.has(id)) { prefetch(i); return; }
      // the opening line and the connections follow: one request at a time (a newer aim aborts
      // the older), cached, and laid out when the browser is idle rather than inside a frame
      if (peekCtl) peekCtl.abort();
      const ctl = peekCtl = new AbortController(); peekBusy = true;
      fetch("/api/atlas/peek?id=" + id, { signal: ctl.signal })
        .then((r) => (r.ok ? r.json() : null))
        .then((p) => {
          if (!p) { if (aim === i) show(i, tap); return; }
          peeks.set(id, p);
          if (aim === i) idle(() => { if (aim === i) { show(i, tap); prefetch(i); } });
        })
        .catch(() => {}).finally(() => { if (peekCtl === ctl) peekBusy = false; });
    };

    // ---- pointers ----
    // one pointer: drag orbits; right-drag, middle-drag or shift-drag pans; a press that does not
    // move is a click. two pointers: pinch zooms around their midpoint and pans with it.
    // with a mouse the preview follows the pointer, a click opens the article and a double
    // click zooms in; by touch, a tap shows the preview and tapping the preview opens it
    const touches = new Map();
    let pinch = null, clickT = 0, lastClick = null, hoverE = null, hoverQ = 0, anchor = null, dwellT = 0;
    const retarget = () => {
      if (aim < 0 || !hoverE || drag) return;
      const [x, y] = local(hoverE), o = aim * 3, q = project(P[o], P[o + 1], P[o + 2]);
      const dd = Math.hypot(q[0] - x, q[1] - y);
      if (dd < 9) return;                                  // still on it
      const j = nearest(hoverE);
      if (j >= 0 && j !== aim) { point(j, false); return; }
      if (dd > 44) { unaim(); anchor = null; }
    };
    const chrome = (t) => t === tag || t === htag || t === closeBtn || peek.contains(t) || zoomBox.contains(t) || labels.some((l) => l.e === t);
    atlas.addEventListener("contextmenu", (e) => { if (!chrome(e.target)) e.preventDefault(); });
    let engaged = false, hintT = 0;
    const hint = el("span", "atlas-hint"); hint.hidden = true;
    hint.textContent = (/Mac|iP/.test(navigator.platform) ? "⌘" : "ctrl") + " + scroll to zoom";
    atlas.addEventListener("pointerdown", (e) => {
      engaged = true; hint.hidden = true;
      if (chrome(e.target)) return;
      if (shut()) { expand(); return; }
      if (ringed()) return;
      land();
      touches.set(e.pointerId, local(e));
      try { atlas.setPointerCapture(e.pointerId); } catch {}
      if (touches.size === 2) {
        const [a, b] = [...touches.values()];
        pinch = { d: Math.hypot(a[0] - b[0], a[1] - b[1]), mx: (a[0] + b[0]) / 2, my: (a[1] + b[1]) / 2 };
        drag = null; unaim(); return;
      }
      drag = { tagged: hits[htags.indexOf(e.target.closest?.(".hit-tag"))], x: e.clientX, y: e.clientY, lx: e.clientX, ly: e.clientY, ry, rx, moved: false, pan: e.button === 2 || e.button === 1 || e.shiftKey };
    });
    atlas.addEventListener("pointermove", (e) => {
      if (ringed()) return;
      if (touches.has(e.pointerId)) touches.set(e.pointerId, local(e));
      if (pinch && touches.size === 2) {
        const [a, b] = [...touches.values()];
        const d = Math.hypot(a[0] - b[0], a[1] - b[1]), mx = (a[0] + b[0]) / 2, my = (a[1] + b[1]) / 2;
        const S = base * tz;
        move(-(mx - pinch.mx) / S, (my - pinch.my) / S);
        if (pinch.d > 0) zoomAt(mx, my, d / pinch.d);
        pinch = { d, mx, my }; z = tz; tgt.splice(0, 3, ...tt);   // fingers move the map directly, no easing
        return;
      }
      if (!drag) {
        if (e.pointerType !== "mouse" || chrome(e.target) || shut()) return;
        const t = hits[htags.indexOf(e.target.closest?.(".hit-tag"))] || (lit ? hitAt(e) : null);
        if (lit) { lightHit(t); atlas.classList.toggle("aim", !!t); }
        if (t) { if (aim >= 0) unaim(); return; }
        // a preview opens once the pointer settles (~90 ms within a few pixels, so a hand's tremor
        // still counts) and then sticks: it follows its point as the map turns, swaps in place when
        // the pointer reaches another point, and closes only when the pointer leaves the neighbourhood.
        // the map turning under a still pointer never opens one
        hoverE = { clientX: e.clientX, clientY: e.clientY };
        if (aim >= 0) { if (!hoverQ) hoverQ = requestAnimationFrame(() => { hoverQ = 0; retarget(); }); return; }
        if (!anchor || Math.hypot(e.clientX - anchor[0], e.clientY - anchor[1]) > 5) {
          anchor = [e.clientX, e.clientY]; clearTimeout(dwellT);
          dwellT = setTimeout(() => { if (hoverE && !drag && !pinch && aim < 0) point(nearest(hoverE), false); }, 90);
        }
        return;
      }
      const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
      if (Math.abs(dx) + Math.abs(dy) > 5 && !drag.moved) { drag.moved = true; atlas.classList.add(drag.pan ? "panning" : "turning"); unaim(); }
      if (!drag.moved) return;
      const dtm = Math.max(4, e.timeStamp - (drag.t || e.timeStamp - 16)); drag.t = e.timeStamp;
      if (drag.pan) {
        const S = base * tz, du = -(e.clientX - drag.lx) / S, dv = (e.clientY - drag.ly) / S;
        move(du, dv); tgt.splice(0, 3, ...tt);
        drag.vu = du / dtm; drag.vv = dv / dtm;
        drag.lx = e.clientX; drag.ly = e.clientY;
      } else {
        const nry = drag.ry + dx * 0.007, nrx = Math.max(-1.5, Math.min(1.5, drag.rx + dy * 0.007));
        drag.vry = (nry - ry) / dtm; drag.vrx = (nrx - rx) / dtm; ry = nry; rx = nrx;
      }
    });
    const release = (e) => {
      if (ringed()) { touches.delete(e.pointerId); drag = null; return; }
      touches.delete(e.pointerId);
      if (pinch) { if (touches.size < 2) pinch = null; drag = null; return; }
      const was = drag; drag = null; atlas.classList.remove("turning", "panning");
      // a flick keeps the map moving for a moment
      if (was && was.moved && !still && e.type === "pointerup" && e.timeStamp - (was.t || 0) < 90)
        spin = was.pan ? { pu: was.vu || 0, pv: was.vv || 0 } : { vry: was.vry || 0, vrx: was.vrx || 0 };
      if (!was || was.moved || was.pan || e.type !== "pointerup") return;
      const [x, y] = local(e);
      if (was.tagged) { go(was.tagged); return; }
      const hk = lit ? hitAt(e) : null;
      if (hk && e.pointerType === "mouse") { go(hk); return; }
      if (hk) { unaim(); if (ring === hk) go(hk); else lightHit(hk); return; }   // by touch: name it first; the name opens it
      if (e.pointerType !== "mouse") { point(nearest(e), true); return; }
      // a second click soon after, near the first, is a double click: zoom in there
      if (lastClick && e.timeStamp - lastClick.t < 280 && Math.hypot(x - lastClick.x, y - lastClick.y) < 8) {
        clearTimeout(clickT); lastClick = null; zoomAt(x, y, 2.5); return;
      }
      lastClick = { t: e.timeStamp, x, y };
      const best = nearest(e);
      clearTimeout(clickT);
      if (best >= 0) clickT = setTimeout(() => { location.href = "/atlas/open?id=" + ids[best]; }, 280);
    };
    atlas.addEventListener("pointerup", release);
    atlas.addEventListener("pointercancel", release);
    atlas.addEventListener("pointerleave", (e) => {
      if (e.pointerType !== "mouse") return;
      engaged = false;
      unaim();
      if (lit) lightHit(null);
    });
    // scroll zooms toward the pointer; a trackpad pinch arrives as ctrl+wheel (Safari: gesture events)
    atlas.addEventListener("wheel", (e) => {
      if (shut() || ringed()) return;   // the strip, and the ring, let the page scroll
      // a lit map sits in a page: a plain wheel scrolls the page unless the map was clicked into
      if (lit && !engaged && !e.ctrlKey && !e.metaKey) {
        hint.hidden = false; clearTimeout(hintT); hintT = setTimeout(() => { hint.hidden = true; }, 1400);
        return;
      }
      e.preventDefault();
      const dy = e.deltaY * (e.deltaMode === 1 ? 33 : e.deltaMode === 2 ? 400 : 1);
      const [x, y] = local(e); zoomAt(x, y, Math.exp(-dy * (e.ctrlKey ? 0.01 : 0.0018)));
    }, { passive: false });
    let gs = 1;
    atlas.addEventListener("gesturestart", (e) => { e.preventDefault(); gs = 1; });
    atlas.addEventListener("gesturechange", (e) => {
      e.preventDefault(); const [x, y] = local(e); zoomAt(x, y, e.scale / gs); gs = e.scale;
    });
    document.addEventListener("keydown", (e) => {
      if (e.key !== "Escape") return;
      if (/input|textarea/i.test(document.activeElement?.tagName || "")) return;
      if (closeBtn && atlas.classList.contains("open")) { closeBtn.click(); return; }
      if (lit) { fit(); return; }
      if (tz <= 1.001) return;
      reset();
    });

    // the marker follows the search box: where would this query land?
    let lt = 0, ctl = null;
    const located = new Map();   // query -> where it landed, so retyping costs nothing
    if (mode === "landing" && input) input.addEventListener("input", () => {
      clearTimeout(lt); if (ctl) ctl.abort();
      const text = input.value.trim();
      if (text.length < 3) { mark(home); return; }
      const go = (f) => mark(f ? { p: f.p, near: f.near, title: text, href: "/search?q=" + encodeURIComponent(text) } : null);
      if (located.has(text)) { go(located.get(text)); return; }
      lt = setTimeout(async () => {
        ctl = new AbortController();
        try {
          const f = await (await fetch("/api/atlas/locate?q=" + encodeURIComponent(text), { signal: ctl.signal })).json();
          located.set(text, f);
          if (input.value.trim() !== text) return;
          go(f);
        } catch {}
      }, 600);
    });

    const items = (list) => (list || []).filter((t) => t && t.p);
    // debugging: atlas._bench(n) draws n turning frames and times them, with the GPU finished
    // debugging: atlas._view(ry, rx, zoom, [x, y, z]) puts the camera somewhere exact, held still
    atlas._view = (ry_, rx_, zoom, t) => { ry = ry_; rx = rx_; tz = z = zoom; tt.splice(0, 3, ...t); tgt.splice(0, 3, ...t); hold = true; dirty = true; };
    var hold = false;
    atlas._den = () => ({ gridMean, got, sample: Array.from(DEN.subarray(0, 8)).map((x) => +x.toFixed(2)), loc: gl.getAttribLocation(prog, "den") });
    var benching = false;
    atlas._bench = (n = 30, zoom = 1) => {
      benching = true;
      tz = z = zoom; const ms = [], t0 = performance.now();
      for (let i = 0; i < n; i++) { ry += 0.02; dirty = true; const a = performance.now(); frame(t0 + i * 40 + 1e6); gl.finish(); ms.push(performance.now() - a); }
      ms.sort((x, y) => x - y);
      const r = atlas.getBoundingClientRect(), hv = [];
      for (let i = 0; i < 10; i++) { ry += 0.02; frames++; const a = performance.now(); nearest({ clientX: r.left + r.width * (0.3 + i * 0.04), clientY: r.top + r.height * 0.5 }); hv.push(performance.now() - a); }
      hv.sort((x, y) => x - y); benching = false;
      return { w, h, drawn: ranges().reduce((s, [a, b]) => s + b - a, 0), frameMedianMs: +ms[n >> 1].toFixed(1), frameP90Ms: +ms[Math.floor(n * 0.9)].toFixed(1), hoverMedianMs: +hv[5].toFixed(1) };
    };
    return {
      setHits(list) { hits = items(list); tagHits(); relabel(); },
      setNeighbours(list) { nbrs = items(list); relabel(); },
      setLinks(list) { lnks = items(list); relabel(); },
      setCenter(p) { center = p || null; dirty = true; },
      focus(k) { lightHit(hits[k] || null); },
      fit, reset,
      // for modules built on the map (atlas-nav.js)
      ringDot(t) { lightHit(t || null); },
      open() { if (shut()) expand(); },
      redraw() { dirty = true; },
      project: (p) => project(...p),
      el: atlas,
    };
  };

  // ---- the ring: an article's neighbours by true similarity ----
  // The map squeezes meaning into three dimensions, so distances on it lie a little. The ring
  // puts the article at the centre and each neighbour at a radius of 1 - its cosine similarity
  // to it, measured on the full vectors. Around the ring neighbours are ordered by a walk from
  // each to the nearest next one on the map, so related ones sit together. Links are hollow.
  const ringView = (root, me, near, links) => {
    const linked = new Set(links.map((t) => t.href));
    const seen = new Set(near.map((t) => t.href));
    const dots = [...near.map((t) => ({ ...t, n: true, l: linked.has(t.href) })), ...links.filter((t) => !seen.has(t.href)).map((t) => ({ ...t, n: false, l: true }))]
      .filter((t) => typeof t.cos === "number");
    if (!dots.length) return null;
    // the walk: start at the most similar, step to the nearest unvisited on the map
    const order = [], left = dots.slice().sort((a, b) => b.cos - a.cos);
    let at = left.shift(); order.push(at);
    while (left.length) {
      let bi = 0, bd = Infinity;
      left.forEach((t, i) => { const d = Math.hypot(t.p[0] - at.p[0], t.p[1] - at.p[1], t.p[2] - at.p[2]); if (d < bd) { bd = d; bi = i; } });
      at = left.splice(bi, 1)[0]; order.push(at);
    }
    order.forEach((t, i) => { t.a = (i / order.length) * Math.PI * 2 - Math.PI / 2; });
    // guide rings every 0.05 when the neighbours are close together, every 0.1 otherwise
    const cmax = Math.max(...dots.map((t) => t.cos)), cmin = Math.min(...dots.map((t) => t.cos));
    const step = cmax - cmin < 0.2 ? 0.05 : 0.1;
    const hi = Math.min(1, Math.ceil(cmax / step + 1e-6) * step), lo = Math.max(0, Math.floor(cmin / step - 1e-6) * step);
    const cv = document.createElement("canvas"); cv.className = "atlas-ring"; root.append(cv);
    const tag = document.createElement("a"); tag.className = "atlas-tag hit-tag ring-tag"; tag.hidden = true; root.append(tag);
    const g = cv.getContext("2d");
    let w = 0, h = 0, hover = null, R0 = 0;
    const draw = () => {
      if (!root.classList.contains("ringed")) return;
      w = root.clientWidth; h = root.clientHeight;
      // hidden or collapsed panel: nothing to draw, and the radii would go negative
      if (Math.min(w, h) < 60) return;
      const dpr = devicePixelRatio || 1;
      cv.width = w * dpr; cv.height = h * dpr; cv.style.width = w + "px"; cv.style.height = h + "px";
      g.setTransform(dpr, 0, 0, dpr, 0, 0); g.clearRect(0, 0, w, h);
      const css = getComputedStyle(document.documentElement), v = (n) => css.getPropertyValue(n).trim();
      const fg = v("--fg"), mu = v("--mu"), ac = v("--ac");
      const cx = w / 2, cy = h / 2, small = h < 160;
      R0 = Math.min(w, h) / 2 - (small ? 8 : 34);
      // nearer the centre is closer in meaning; the centre itself would be the article's own 1.0
      const rad = (c) => 18 + ((hi - c) / Math.max(0.05, hi - lo)) * (R0 - 18);
      g.font = "10.5px " + v("--mono"); g.textAlign = "left"; g.textBaseline = "middle";
      for (let c = hi; c >= lo - 1e-6; c -= step) {
        const r = rad(c);
        g.strokeStyle = mu; g.globalAlpha = 0.25; g.lineWidth = 1;
        g.beginPath(); g.arc(cx, cy, r, 0, Math.PI * 2); g.stroke();
        if (!small) { g.globalAlpha = 0.7; g.fillStyle = mu; g.fillText(c.toFixed(step < 0.1 ? 2 : 1), cx + r * Math.cos(-0.35) + 3, cy + r * Math.sin(-0.35)); }
      }
      for (const t of dots) { const r = rad(t.cos); t.x = cx + r * Math.cos(t.a); t.y = cy + r * Math.sin(t.a); }
      g.lineWidth = 1;
      for (const t of dots) {
        g.strokeStyle = t.n ? ac : fg; g.globalAlpha = t === hover ? 0.7 : t.n ? 0.25 : 0.14;
        g.beginPath(); g.moveTo(cx, cy); g.lineTo(t.x, t.y); g.stroke();
      }
      const sq = (x, y, s) => g.fillRect(Math.round(x - s / 2), Math.round(y - s / 2), s, s);
      for (const t of dots) {
        const s = t === hover ? 9 : small ? 4 : 6;
        if (t.n) { g.globalAlpha = 0.85; g.fillStyle = ac; sq(t.x, t.y, s); }
        if (t.l) { g.globalAlpha = 0.85; g.strokeStyle = fg; const k = s + (t.n ? 5 : 1); g.strokeRect(Math.round(t.x - k / 2) + 0.5, Math.round(t.y - k / 2) + 0.5, k - 1, k - 1); }
      }
      g.globalAlpha = 1; g.fillStyle = ac; sq(cx, cy, small ? 6 : 9);
      if (hover) {
        tag.hidden = false; tag.textContent = (hover.title.length > 48 ? hover.title.slice(0, 46).trimEnd() + "…" : hover.title) + "  " + hover.cos.toFixed(2);
        tag.href = hover.href; tag.title = hover.title;
        const right = hover.x > w * 0.6;
        tag.style.transform = `translate(${Math.round(hover.x)}px,${Math.round(hover.y)}px) translate(${right ? "calc(-100% - 12px)" : "12px"},-50%)`;
      } else tag.hidden = true;
    };
    const pick = (e) => {
      const r = root.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top;
      let best = null, bd = 14 * 14;
      for (const t of dots) { const d = (t.x - x) ** 2 + (t.y - y) ** 2; if (d < bd) { bd = d; best = t; } }
      return best;
    };
    const set = (t) => { if (t !== hover) { hover = t; draw(); } root.classList.toggle("aim", !!t); };
    const live = () => root.classList.contains("ringed") && !(matchMedia("(max-width: 899px)").matches && !root.classList.contains("open"));
    cv.addEventListener("pointermove", (e) => { if (e.pointerType === "mouse" && live()) set(pick(e)); });
    cv.addEventListener("pointerleave", (e) => { if (e.pointerType === "mouse") set(null); });
    cv.addEventListener("click", (e) => {
      if (!live()) return;
      const t = pick(e);
      if (!t) { set(null); return; }
      if (e.pointerType === "mouse" || t === hover) location.href = t.href; else set(t);
    });
    tag.addEventListener("pointerdown", (e) => e.stopPropagation());
    new ResizeObserver(draw).observe(root);
    new MutationObserver(draw).observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return { draw };
  };

  // ---- search results: "more results" appends the next page in place ----
  // Without the script the link is a plain ?page=N address.
  document.addEventListener("click", async (e) => {
    const a = e.target.closest?.(".more-link");
    if (!a || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const list = $(".results .hits");
    if (!list) return;
    e.preventDefault();
    if (a.dataset.busy === "1") return;
    a.dataset.busy = "1"; a.textContent = "loading…";
    try {
      const doc = new DOMParser().parseFromString(await (await fetch(a.href)).text(), "text/html");
      const added = $$(".results .hits > .hit", doc);
      list.append(...added.map((li) => document.importNode(li, true)));
      const next = $(".more-link", doc), meta = $(".results .meta"), nmeta = $(".results .meta", doc);
      if (meta && nmeta) meta.textContent = `1–${list.children.length} of ${nmeta.textContent.replace(/^.*? of /, "")}`;
      if (next) { a.href = next.href; a.dataset.page = next.dataset.page; a.textContent = "more results"; a.dataset.busy = ""; }
      else a.closest(".more").hidden = true;
      $("#atlas")?.dispatchEvent(new Event("hits-added"));
    } catch { location.href = a.href; }
  });

  // ---- the atlas on each page ----
  const atlasData = (root) => { try { return JSON.parse($("script.atlas-data", root)?.textContent || "{}"); } catch { return {}; } };
  const dotsOf = (list) => (list || []).map(([x, y, z, title, slug, cos]) => ({ p: [x, y, z], title, href: slug ? "/article/" + encodeURIComponent(slug) : "", cos }));
  // modules built on the map (atlas-nav.js) hear about it here; they draw through root.onAtlasDraw
  const overlayOf = (root) => (...a) => root.onAtlasDraw?.(...a);
  const ready = (root, detail) => { root.atlas = detail; root.dispatchEvent(new CustomEvent("atlas-ready", { detail, bubbles: true })); };
  const bootAtlas = async (root) => {
    const mode = root.dataset.mode || "landing";
    if (mode === "landing") { const api = await createAtlas(root, { overlay: overlayOf(root) }); if (api) ready(root, { api, mode }); return; }
    if (mode === "search") {
      let rows = $$(".hit[data-pos]");
      if (!rows.length) return;
      const light = (k) => rows.forEach((r, j) => r.classList.toggle("lit", j === k));
      const api = await createAtlas(root, { mode, compact: true, onHover: light, overlay: overlayOf(root) });
      if (!api) return;
      root.parentElement.classList.add("with-map");
      // rows (from the first page, or appended by "load more") become hits on the map
      const sync = () => {
        rows = $$(".hit[data-pos]");
        api.setHits(rows.map((row) => ({ p: row.dataset.pos.split(",").map(Number), href: $("a", row).href, title: $(".hit-title", row)?.textContent || "" })));
        rows.forEach((row) => {
          if (row.dataset.wired) return;
          row.dataset.wired = "1";
          row.addEventListener("mouseenter", () => api.focus(rows.indexOf(row)));
          row.addEventListener("mouseleave", () => api.focus(-1));
          row.addEventListener("focusin", () => api.focus(rows.indexOf(row)));
        });
      };
      sync(); api.setNeighbours(dotsOf(atlasData(root).near)); api.fit();
      root.addEventListener("hits-added", sync);
      ready(root, { api, mode });
      return;
    }
    if (mode === "article") {
      const d = atlasData(root);
      if (!d.self) return;
      const api = await createAtlas(root, { mode, compact: true, overlay: overlayOf(root), onPick: (t) => !!root.onAtlasPick?.(t) });
      if (!api) return;
      const [me] = dotsOf([d.self]);
      const near = dotsOf(d.near), links = dotsOf(d.links);
      api.setCenter(me.p); api.setHits([me]); api.setNeighbours(near); api.setLinks(links); api.fit();
      // map | ring, remembered
      const views = $(".amap-views", root.closest(".amap-wrap") || document);
      const ring = ringView(root, me, near, links);
      if (!views || !ring) { ready(root, { api, mode, data: d, show: () => {} }); return; }
      views.hidden = false;
      const show = (view) => {
        if (view === "ring" && root.classList.contains("walking")) view = "map";   // walk lives on the map
        root.classList.toggle("ringed", view === "ring");
        $$("button", views).forEach((b) => b.classList.toggle("on", b.dataset.view === view));
        try { localStorage.setItem("atlasView", view); } catch {}
        ring.draw();
      };
      views.addEventListener("click", (e) => { const b = e.target.closest("button"); if (b) show(b.dataset.view); });
      let pref = "map"; try { pref = localStorage.getItem("atlasView") || "map"; } catch {}
      show(pref);
      ready(root, { api, mode, data: d, show });
      return;
    }
  };
  const atlasEl = $("#atlas");
  if (atlasEl) bootAtlas(atlasEl);

  // ---- landing: one leveled article, shown at each level in turn ----------
  const demo = $("#demo");
  if (demo) {
    let demos = [];
    try { demos = JSON.parse($("#demo-data").textContent); } catch {}
    if (demos.length && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      const head = $("#demo-head"), text = $("#demo-text");
      let di = 0, li = 0;
      const show = () => {
        const d = demos[di];
        demo.href = "/article/" + d.slug;
        head.replaceChildren(d.title);
        d.levels.forEach(([label], i) => {
          head.append(" · ");
          const el = document.createElement(i === li ? "b" : "span");
          el.textContent = label.toLowerCase();
          head.append(el);
        });
        text.textContent = d.levels[li][1];
      };
      setInterval(() => {
        if (document.hidden || demo.matches(":hover")) return;
        li++;
        if (li >= demos[di].levels.length) { li = 0; di = (di + 1) % demos.length; }
        demo.classList.add("fading");
        setTimeout(() => { show(); demo.classList.remove("fading"); }, 160);
      }, 4200);
    }
  }
  // ---- article images: lightbox --------------------------------------------
  // Any img.lb (lead, inline figures, gallery) opens a larger copy with its caption
  // and credit. Esc closes, arrows step, swipe on touch. While open, the page's own
  // keys are held back.
  (() => {
    const imgs = () => $$(".article img.lb").filter((i) => !i.closest(".nsfw"));
    // a veiled image: the first click (or Enter) shows it, the next opens it
    const unveil = (e) => {
      const f = e.target.closest?.("figure.nsfw");
      if (!f || e.target.closest("a") || (e.type === "keydown" && e.key !== "Enter" && e.key !== " ")) return;
      e.preventDefault(); e.stopPropagation();
      f.classList.remove("nsfw"); f.removeAttribute("tabindex"); f.removeAttribute("role"); f.removeAttribute("aria-label");
    };
    document.addEventListener("click", unveil, true);
    document.addEventListener("keydown", unveil, true);
    if (!$(".article img.lb")) return;
    let box = null, at = 0, x0 = null;
    const close = () => { if (box) { box.hidden = true; document.documentElement.classList.remove("lb-open"); } };
    const show = (i) => {
      const list = imgs();
      if (!list.length) return close();
      at = (i + list.length) % list.length;
      const im = list[at];
      const big = box.querySelector(".lb-img");
      big.src = im.dataset.full || im.currentSrc || im.src;
      big.alt = im.alt || "";
      box.querySelector(".lb-cap").textContent = im.dataset.caption || "";
      box.querySelector(".lb-credit").href = im.dataset.credit || "#";
      box.querySelector(".lb-n").textContent = list.length > 1 ? `${at + 1} / ${list.length}` : "";
    };
    const build = () => {
      box = document.createElement("div");
      box.className = "lb-box";
      box.setAttribute("role", "dialog");
      box.setAttribute("aria-modal", "true");
      box.innerHTML = `<button class="lb-x" aria-label="Close">×</button><button class="lb-prev" aria-label="Previous">‹</button><button class="lb-next" aria-label="Next">›</button><figure><img class="lb-img" alt="" referrerpolicy="no-referrer"><figcaption><span class="lb-cap"></span> <a class="lb-credit" target="_blank" rel="noopener noreferrer">Wikimedia ↗</a> <span class="lb-n"></span></figcaption></figure>`;
      document.body.appendChild(box);
      box.addEventListener("click", (e) => {
        if (e.target.closest(".lb-prev")) return show(at - 1);
        if (e.target.closest(".lb-next")) return show(at + 1);
        if (e.target.closest(".lb-credit")) return;
        if (e.target.closest(".lb-x") || !e.target.closest(".lb-img")) close();
      });
      box.addEventListener("touchstart", (e) => { x0 = e.touches.length === 1 ? e.touches[0].clientX : null; }, { passive: true });
      box.addEventListener("touchend", (e) => {
        if (x0 === null) return;
        const dx = e.changedTouches[0].clientX - x0;
        x0 = null;
        if (Math.abs(dx) > 40) show(at + (dx < 0 ? 1 : -1));
      }, { passive: true });
    };
    document.addEventListener("click", (e) => {
      const im = e.target.closest?.(".article img.lb");
      if (!im) return;
      e.preventDefault();
      if (!box) build();
      box.hidden = false;
      document.documentElement.classList.add("lb-open");
      show(imgs().indexOf(im));
    });
    addEventListener("keydown", (e) => {
      if (!box || box.hidden) return;
      e.stopImmediatePropagation();
      if (e.key === "Escape") { e.preventDefault(); close(); }
      else if (e.key === "ArrowLeft") { e.preventDefault(); show(at - 1); }
      else if (e.key === "ArrowRight") { e.preventDefault(); show(at + 1); }
    }, true);
  })();
  // ---- math: bodies carry LaTeX as markdown math; pulldown-cmark emits
  // <span class="math math-inline|math-display">tex</span>. Load KaTeX only when
  // a page has some, and only once the first formula is near the viewport.
  (() => {
    const els = $$(".math");
    if (!els.length) return;
    let loading = null;
    const load = () => loading || (loading = new Promise((ok, fail) => {
      const css = document.createElement("link");
      css.rel = "stylesheet"; css.href = "/static/katex/katex.min.css";
      document.head.append(css);
      const s = document.createElement("script");
      s.src = "/static/katex/katex.min.js"; s.onload = ok; s.onerror = fail;
      document.head.append(s);
    }));
    const render = (el) => {
      if (el.dataset.tex !== undefined) return;
      const tex = el.textContent;
      el.dataset.tex = tex;
      try {
        window.katex.render(tex, el, {
          displayMode: el.classList.contains("math-display"),
          throwOnError: false, output: "htmlAndMathml", strict: "ignore",
        });
      } catch { el.textContent = tex; }
    };
    const io = new IntersectionObserver((entries) => {
      const near = entries.filter((e) => e.isIntersecting).map((e) => e.target);
      if (!near.length) return;
      load().then(() => near.forEach((el) => { io.unobserve(el); render(el); })).catch(() => {});
    }, { rootMargin: "600px 0px" });
    els.forEach((el) => io.observe(el));
  })();
})();
