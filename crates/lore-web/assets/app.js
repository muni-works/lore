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
    if (!links.length || !("IntersectionObserver" in window)) return;
    const byId = new Map(links.map((a) => [a.getAttribute("href").slice(1), a]));
    const vis = new Set();
    io = new IntersectionObserver((es) => {
      for (const e of es) e.isIntersecting ? vis.add(e.target.id) : vis.delete(e.target.id);
      const first = [...byId.keys()].find((id) => vis.has(id));
      if (!first) return;
      links.forEach((a) => a.classList.toggle("active", a === byId.get(first)));
    }, { rootMargin: "-76px 0px -60% 0px" });
    byId.forEach((_, id) => { const h = document.getElementById(id); if (h) io.observe(h); });
  };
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
      watchToc();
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

  // ---- landing: the atlas --------------------------------------------------
  // The corpus as a cloud of flat square points that turns slowly. Drag to turn it,
  // click a point to open its article; the amber marker is today's article, and it
  // moves to wherever a search would land.
  const atlas = $("#atlas");
  if (atlas) (async () => {
    let meta, buf;
    try {
      const v = "?v=" + atlas.dataset.built;
      [meta, buf] = await Promise.all([
        fetch("/api/atlas" + v).then((r) => r.json()),
        fetch("/api/atlas/points" + v).then((r) => r.arrayBuffer()),
      ]);
    } catch { atlas.hidden = true; return; }
    const m = meta.points, ids = new Uint32Array(buf, 0, m), raw = new Uint16Array(buf, m * 4, m * 3);
    const P = Float32Array.from(raw, (x) => x / 32767.5 - 1);
    // the first `titled` points carry a title, fetched after the first paint, so previews need no request
    const T = meta.titled || 0, titles = [];
    if (T) fetch("/api/atlas/titles?v=" + atlas.dataset.built).then((r) => r.text()).then((t) => {
      for (const line of t.split("\n")) { const k = line.indexOf("\t"); titles.push([line.slice(0, k), line.slice(k + 1)]); }
    }).catch(() => {});
    // the cloud fills the view at every angle: each frame measures its projected extent and the
    // scale and centre ease toward fitting it, so the whole map is always in sight
    let fitS = 0, fitX = 0, fitY = 0;
    const SX = new Float32Array(m), SY = new Float32Array(m), SZ = new Float32Array(m);
    const cv = $("#atlas-canvas"), g = cv.getContext("2d");
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    const el = (tag, cls) => { const e = document.createElement(tag); e.className = cls; atlas.append(e); return e; };
    const labels = meta.labels.map(([name, x, y, z], i) => {
      const e = el("span", "atlas-label" + (i >= 7 ? " minor" : "")); e.textContent = name;
      return { e, p: [x, y, z] };
    });
    const flame = el("span", "atlas-flame"), tag = el("a", "atlas-tag"), peek = el("a", "atlas-peek");
    peek.hidden = true;
    const home = atlas.dataset.pos
      ? { p: atlas.dataset.pos.split(",").map(Number), title: atlas.dataset.title, href: "/article/" + atlas.dataset.slug }
      : null;
    let target = null, cur = null;
    const mark = (t) => {
      target = t; flame.hidden = tag.hidden = !t;
      if (!t) { cur = null; return; }
      tag.textContent = t.title; tag.href = t.href;
      if (!cur || still) cur = t.p.slice();
    };
    mark(home);

    // points are written straight into a pixel buffer: far cheaper than a rect per point
    let fg, lut, img = null, px = null, acc = null;
    const rgba = (hex, a) => { const n = parseInt(hex.trim().slice(1), 16); return ((a * 255) << 24 | (n & 255) << 16 | (n >> 8 & 255) << 8 | n >> 16) >>> 0; };
    // points pile up: a pixel's colour comes from how much lands on it, so dense regions read as
    // brighter ground instead of one flat blob. lut maps accumulated weight to a colour, muted to text.
    const colours = () => {
      const s = getComputedStyle(document.documentElement), hex = (v) => parseInt(v.trim().slice(1), 16);
      const a = hex(s.getPropertyValue("--mu")), b = hex(s.getPropertyValue("--fg"));
      fg = rgba(s.getPropertyValue("--fg"), 1);
      lut = new Uint32Array(256);
      for (let k = 1; k < 256; k++) {
        const wgt = k / 32, al = 1 - Math.exp(-wgt * 1.4), t = Math.min(1, Math.max(0, (wgt - 1.2) / 4));
        const ch = (sh) => Math.round(((a >> sh) & 255) * (1 - t) + ((b >> sh) & 255) * t);
        lut[k] = ((al * 255) << 24 | ch(0) << 16 | ch(8) << 8 | ch(16)) >>> 0;
      }
    };
    colours();
    new MutationObserver(colours).observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    matchMedia("(prefers-color-scheme: dark)").addEventListener("change", colours);

    let ry = 0.6, rx = -0.28, drag = null, seen = true, w = 0, h = 0, dpr = 1, scale = 1;
    let cy, sy, cx, sx;
    const project = (x, y, z) => {
      const X = x * cy + z * sy, Z0 = -x * sy + z * cy, Y = y * cx - Z0 * sx, Z = y * sx + Z0 * cx, k = 1 / (1 + Z * 0.25);
      return [w / 2 + (X * k - fitX) * fitS, h / 2 - (Y * k - fitY) * fitS, Z];
    };
    const put = (e, x, y, shift) => { e.style.transform = `translate(${Math.round(x)}px,${Math.round(y)}px) translate(${shift})`; };
    let last = 0;
    const frame = (now) => {
      requestAnimationFrame(frame);
      if (!seen || document.hidden) return;
      // the slow turn needs no more than 30 frames a second; dragging gets every frame
      if (!drag && now - last < 32) return;
      const dt = Math.min(100, now - last); last = now;
      const nw = atlas.clientWidth, nh = atlas.clientHeight, nd = 1;   // one canvas pixel per CSS pixel: square points either way, and a quarter of the work on retina
      if (nw !== w || nh !== h || nd !== dpr || !img) {
        w = nw; h = nh; dpr = nd; cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr);
        img = g.createImageData(cv.width, cv.height); px = new Uint32Array(img.data.buffer); acc = new Uint8Array(cv.width * cv.height);
      }

      if (!still && !drag && aim < 0) ry += dt * 0.00013;    // hold still while a point is being read
      cy = Math.cos(ry); sy = Math.sin(ry); cx = Math.cos(rx); sx = Math.sin(rx);
      if (cur && target) for (let j = 0; j < 3; j++) cur[j] += (target.p[j] - cur[j]) * 0.12;

      const W = cv.width, H = cv.height, d = Math.max(1, Math.round(dpr)), hw = w / 2, hh = h / 2;
      acc.fill(0);
      const dot = (i, colour) => {
        const x0 = Math.round(SX[i] * dpr), y0 = Math.round(SY[i] * dpr);
        if (x0 < 0 || y0 < 0 || x0 + d > W || y0 + d > H) return;
        for (let b = 0; b < d; b++) { const row = (y0 + b) * W + x0; for (let a = 0; a < d; a++) px[row + a] = colour; }
      };
      let x0 = 1e9, x1 = -1e9, y0 = 1e9, y1 = -1e9;
      for (let i = 0, o = 0; i < m; i++, o += 3) {
        const x = P[o], y = P[o + 1], z = P[o + 2];
        const X = x * cy + z * sy, Z0 = -x * sy + z * cy, Z = y * sx + Z0 * cx, k = 1 / (1 + Z * 0.25);
        const ux = X * k, uy = (y * cx - Z0 * sx) * k;
        SX[i] = ux; SY[i] = uy; SZ[i] = Z;
        if (ux < x0) x0 = ux; if (ux > x1) x1 = ux; if (uy < y0) y0 = uy; if (uy > y1) y1 = uy;
      }
      const tS = Math.min((w - 48) / (x1 - x0), (h - 32) / (y1 - y0)), tX = (x0 + x1) / 2, tY = (y0 + y1) / 2;
      const ease = fitS && !still ? 0.06 : 1;
      fitS += (tS - fitS) * ease; fitX += (tX - fitX) * ease; fitY += (tY - fitY) * ease;
      for (let i = 0; i < m; i++) { SX[i] = hw + (SX[i] - fitX) * fitS; SY[i] = hh - (SY[i] - fitY) * fitS; }
      // far points weigh less than near ones; the neighbourhood of the marker is drawn over the top
      for (let i = 0; i < m; i++) {
        const x0 = Math.round(SX[i] * dpr), y0 = Math.round(SY[i] * dpr);
        if (x0 < 0 || y0 < 0 || x0 + d > W || y0 + d > H) continue;
        const add = SZ[i] > 0 ? 7 : 16;
        for (let b = 0; b < d; b++) { const row = (y0 + b) * W + x0; for (let c = 0; c < d; c++) { const v = acc[row + c] + add; acc[row + c] = v > 255 ? 255 : v; } }
      }
      px.fill(0);
      const r0 = Math.max(0, Math.floor(hh - (y1 - fitY) * fitS) - 2), r1 = Math.min(H, Math.ceil(hh - (y0 - fitY) * fitS) + 3);
      for (let k = r0 * W, e = r1 * W; k < e; k++) { const a = acc[k]; if (a) px[k] = lut[a]; }
      if (cur) for (let i = 0, o = 0; i < m; i++, o += 3) {
        const a = P[o] - cur[0], b = P[o + 1] - cur[1], c = P[o + 2] - cur[2];
        if (a * a + b * b + c * c < 0.018) dot(i, fg);
      }
      if (aim >= 0) {   // the point under the pointer, larger; not amber: the marker is the only flame
        const x0 = Math.round(SX[aim] * dpr) - d, y0 = Math.round(SY[aim] * dpr) - d, e = d * 3;
        if (x0 >= 0 && y0 >= 0 && x0 + e <= W && y0 + e <= H) for (let b = 0; b < e; b++) px.fill(fg, (y0 + b) * W + x0, (y0 + b) * W + x0 + e);
      }
      g.putImageData(img, 0, 0);
      for (const l of labels) { const q = project(...l.p); put(l.e, q[0], q[1], "-50%,-50%"); l.e.style.opacity = q[2] > 0.25 ? 0.35 : 1; }
      if (cur) {
        const q = project(...cur);
        put(flame, q[0], q[1], "-50%,-50%");
        put(tag, q[0], q[1], q[0] > w * 0.6 ? "calc(-100% - 10px),-50%" : "10px,-50%");
      }
    };
    new IntersectionObserver((es) => { seen = es[0].isIntersecting; }).observe(atlas);
    requestAnimationFrame(frame);

    // ---- pointing at points: a preview of the article before the click ----
    let aim = -1, peekCtl = null;
    const peeks = new Map();
    const nearest = (e) => {
      const r = atlas.getBoundingClientRect(), x = e.clientX - r.left, y = e.clientY - r.top;
      let best = -1, bd = 14 * 14;
      for (let i = 0; i < T; i++) {                // only titled points can be picked
        const dd = (SX[i] - x) ** 2 + (SY[i] - y) ** 2 + (SZ[i] > 0 ? 40 : 0);   // prefer the near side
        if (dd < bd) { bd = dd; best = i; }
      }
      return best;
    };
    const unaim = () => { aim = -1; if (peekCtl) peekCtl.abort(); peek.hidden = true; atlas.classList.remove("aim"); };
    const node = (t, text) => { const e = document.createElement(t); e.textContent = text; return e; };
    const show = (i, tap) => {
      const [src, title] = titles[i], p = peeks.get(ids[i]);
      peek.replaceChildren(node("b", p ? p.title : title), node("i", src));
      if (p && p.lead) peek.append(node("span", p.lead));
      peek.href = "/atlas/open?id=" + ids[i]; peek.classList.toggle("tap", tap); peek.hidden = false;
      // beside the point, flipped to stay inside the map
      const pw = peek.offsetWidth, ph = peek.offsetHeight;
      const x = SX[i] + 16 + pw > w ? SX[i] - 16 - pw : SX[i] + 16, y = Math.min(h - ph - 8, Math.max(8, SY[i] - 14));
      peek.style.transform = `translate(${Math.round(Math.max(8, x))}px,${Math.round(y)}px)`;
    };
    const point = (i, tap) => {
      if (i === aim) return;
      unaim();
      if (i < 0 || !titles[i]) return;
      aim = i; atlas.classList.add("aim");
      show(i, tap);                                 // title and source at once, from the loaded titles
      const id = ids[i];
      if (peeks.has(id)) return;
      peekCtl = new AbortController();              // the opening line follows
      fetch("/api/atlas/peek?id=" + id, { signal: peekCtl.signal })
        .then((r) => (r.ok ? r.json() : null))
        .then((p) => { if (!p) return; peeks.set(id, p); if (aim === i) show(i, tap); })
        .catch(() => {});
    };

    // drag turns; a press that does not move is a click on the nearest point.
    // with a mouse the preview follows the pointer and a click opens the article;
    // by touch, a tap shows the preview and tapping the preview opens it
    atlas.addEventListener("pointerdown", (e) => {
      if (e.target === tag || peek.contains(e.target)) return;
      drag = { x: e.clientX, y: e.clientY, ry, rx, moved: false };
      atlas.setPointerCapture(e.pointerId);
    });
    atlas.addEventListener("pointermove", (e) => {
      if (!drag) { if (e.pointerType === "mouse" && e.target !== tag) point(nearest(e), false); return; }
      const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
      if (Math.abs(dx) + Math.abs(dy) > 5 && !drag.moved) { drag.moved = true; atlas.classList.add("turning"); unaim(); }
      if (drag.moved) { ry = drag.ry + dx * 0.007; rx = Math.max(-1.3, Math.min(1.3, drag.rx + dy * 0.007)); }
    });
    const release = (e) => {
      const was = drag; drag = null; atlas.classList.remove("turning");
      if (!was || was.moved || e.type !== "pointerup") return;
      const best = nearest(e);
      if (e.pointerType !== "mouse") { point(best, true); return; }
      if (best >= 0) location.href = "/atlas/open?id=" + ids[best];
    };
    atlas.addEventListener("pointerup", release);
    atlas.addEventListener("pointercancel", release);
    atlas.addEventListener("pointerleave", (e) => { if (e.pointerType === "mouse") unaim(); });

    // the marker follows the search box: where would this query land?
    let lt = 0, ctl = null;
    input.addEventListener("input", () => {
      clearTimeout(lt); if (ctl) ctl.abort();
      const text = input.value.trim();
      if (text.length < 3) { mark(home); return; }
      lt = setTimeout(async () => {
        ctl = new AbortController();
        try {
          const f = await (await fetch("/api/atlas/locate?q=" + encodeURIComponent(text), { signal: ctl.signal })).json();
          if (input.value.trim() !== text) return;
          mark(f ? { p: f.p, title: text, href: "/search?q=" + encodeURIComponent(text) } : null);
        } catch {}
      }, 600);
    });
  })();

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
})();
