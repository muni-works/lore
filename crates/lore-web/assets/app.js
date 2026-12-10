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
  // The corpus as a cloud of flat square points, coloured by region, filling the view.
  // It works like a 3D viewer: drag orbits, scroll or pinch zooms toward the pointer,
  // right-drag or shift-drag pans, double-click zooms in, Esc or reset goes home.
  // Pointing at a point previews its article and draws lines to its nearest articles in
  // meaning; the amber marker is today's article and follows the search box.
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
    const REG = new Uint8Array(buf, m * 10, m);
    const P = Float32Array.from(raw, (x) => x / 32767.5 - 1);
    // the first `titled` points carry a title, fetched after the first paint, so previews need no request
    const T = meta.titled || 0, titles = [];
    if (T) fetch("/api/atlas/titles?v=" + atlas.dataset.built).then((r) => r.text()).then((t) => {
      for (const line of t.split("\n")) { const k = line.indexOf("\t"); titles.push([line.slice(0, k), line.slice(k + 1)]); }
    }).catch(() => {});
    // the frame is sized once to the cloud's reach, so it never breathes as it turns
    let reach = 0;
    { const r = new Float32Array(m); for (let i = 0, o = 0; i < m; i++, o += 3) r[i] = Math.hypot(P[o], P[o + 1], P[o + 2]); r.sort(); reach = r[Math.floor(m * 0.985)] || 1; }
    const SX = new Float32Array(m), SY = new Float32Array(m), SZ = new Float32Array(m);
    const cv = $("#atlas-canvas"), g = cv.getContext("2d");
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    const el = (tag, cls, parent = atlas) => { const e = document.createElement(tag); e.className = cls; parent.append(e); return e; };
    const PAL = 8;
    let dirty = true;   // something changed that the next frame must show
    const labels = meta.labels.map(([name, x, y, z], i) => {
      const e = el("span", "atlas-label" + (i >= 7 ? " minor" : "")); e.textContent = name;
      e.style.setProperty("--sw", `var(--atlas-${(i % PAL) + 1})`);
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
      dirty = true;
    };
    mark(home);

    // ---- colour: every region its own muted tone; hovering a region's name lights it alone ----
    let focus = -1;
    labels.forEach((l, i) => {
      l.e.addEventListener("pointerenter", () => { focus = i; dirty = true; });
      l.e.addEventListener("pointerleave", () => { if (focus === i) focus = -1; dirty = true; });
      l.e.addEventListener("click", (e) => { e.stopPropagation(); const [x, y] = local(e); zoomAt(x, y, 2.5); });
    });
    // points are written straight into a pixel buffer, and pile up: a pixel's colour comes from
    // how much lands on it, so dense ground reads brighter. dim: neutral, behind a focused region;
    // tint: the palette by weight; cls: which palette colour a pixel carries (255 none)
    let fg, line, dim, tint, img = null, px = null, acc = null, cls = null;
    const ramp = (out, off, from, to, fade) => {
      for (let k = 1; k < 256; k++) {
        const wgt = k / 32, al = (1 - Math.exp(-wgt * 1.4)) * fade, t = Math.min(1, Math.max(0, (wgt - 1.2) / 4)) * (to === from ? 0 : 0.55);
        const ch = (sh) => Math.round(((from >> sh) & 255) * (1 - t) + ((to >> sh) & 255) * t);
        out[off + k] = ((al * 255) << 24 | ch(0) << 16 | ch(8) << 8 | ch(16)) >>> 0;
      }
    };
    const colours = () => {
      const s = getComputedStyle(document.documentElement), hex = (v) => parseInt(v.trim().slice(1), 16);
      const mu = hex(s.getPropertyValue("--mu")), f = hex(s.getPropertyValue("--fg"));
      fg = (0xff000000 | (f & 255) << 16 | (f >> 8 & 255) << 8 | f >> 16) >>> 0;
      line = s.getPropertyValue("--fg").trim();
      dim = new Uint32Array(256); tint = new Uint32Array(PAL * 256);
      ramp(dim, 0, mu, mu, 0.3);
      for (let c = 0; c < PAL; c++) { const p = hex(s.getPropertyValue(`--atlas-${c + 1}`)); ramp(tint, c * 256, p, f, 1); }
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
    const zoomAt = (x, y, f) => {
      const nz = Math.max(1, Math.min(24, tz * f)), S = base * tz;
      // keep the spot under the pointer where it is
      const k = 1 - tz / nz;
      tz = nz;
      if (tz === 1) tt.fill(0); else move(((x - w / 2) / S) * k, (-(y - h / 2) / S) * k);
      if (still) { z = tz; tgt.splice(0, 3, ...tt); }
      unaim();
    };
    const reset = () => { tz = 1; tt.fill(0); if (still) { z = 1; tgt.fill(0); } };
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
    let last = 0, drag = null, seen = true, near = null;
    // only the pixels points landed on are touched: cleared from the last frame, coloured in this
    // one, and only the box around them is sent to the screen
    let touched = null, nt = 0, rect = [0, 0, 0, 0];
    const frame = (now) => {
      requestAnimationFrame(frame);
      if (!seen || document.hidden) return;
      const moving = Math.abs(tz - z) > 0.002 * tz || tt.some((v, j) => Math.abs(v - tgt[j]) > 0.0005 / tz);
      const zoomed = tz > 1.001;
      // hold still while a point is being read, a region is focused, or the map is zoomed
      const turning = !still && !drag && aim < 0 && focus < 0 && !zoomed;
      const gliding = cur && target && Math.abs(cur[0] - target.p[0]) + Math.abs(cur[1] - target.p[1]) + Math.abs(cur[2] - target.p[2]) > 1e-4;
      const nw = atlas.clientWidth, nh = atlas.clientHeight;
      // a still map is not drawn again until something changes
      if (!drag && !pinch && !moving && !turning && !gliding && !dirty && nw === w && nh === h) return;
      // the slow turn needs no more than 30 frames a second; dragging and zooming get every frame
      if (!drag && !moving && !dirty && now - last < 32) return;
      dirty = false;
      const dt = Math.min(100, now - last); last = now;
      if (nw !== w || nh !== h || !img) {
        w = nw; h = nh; cv.width = w; cv.height = h;   // one canvas pixel per CSS pixel: square points either way
        img = g.createImageData(w, h); px = new Uint32Array(img.data.buffer); acc = new Uint8Array(w * h); cls = new Uint8Array(w * h).fill(255);
        touched = new Int32Array(w * h + 65536); nt = 0; rect = [0, 0, w, h];
        // fill the height; the near side swells with perspective, so leave it room
        base = Math.min(w * 0.5, h * 0.58) / reach;
      }
      if (moving) { const e = 0.25; z += (tz - z) * e; for (let j = 0; j < 3; j++) tgt[j] += (tt[j] - tgt[j]) * e; }
      else { z = tz; tgt.splice(0, 3, ...tt); }
      atlas.classList.toggle("zoomed", zoomed); resetBtn.hidden = !zoomed;
      if (turning) ry += dt * 0.00013;
      cy = Math.cos(ry); sy = Math.sin(ry); cx = Math.cos(rx); sx = Math.sin(rx);
      if (gliding) for (let j = 0; j < 3; j++) cur[j] += (target.p[j] - cur[j]) * 0.12;

      // points grow as the map is zoomed, so they stay big enough to point at
      const W = w, H = h, hw = w / 2, hh = h / 2, S = base * z, d = Math.min(6, 1 + Math.floor(Math.log2(z) * 1.2));
      // zoomed in, points spread apart: each weighs more, so the ground keeps its colour
      const near1 = Math.round(7 * Math.min(3, Math.sqrt(z))), near2 = Math.round(16 * Math.min(3, Math.sqrt(z)));
      const t0 = tgt[0], t1 = tgt[1], t2 = tgt[2];
      for (let k = 0; k < nt; k++) { const p = touched[k]; acc[p] = 0; cls[p] = 255; px[p] = 0; }
      let [rx0, ry0, rx1, ry1] = rect;   // last frame's box must be cleared on screen too
      let x0 = W, y0 = H, x1 = 0, y1 = 0;
      nt = 0;
      for (let i = 0, o = 0; i < m; i++, o += 3) {
        const x = P[o] - t0, y = P[o + 1] - t1, zz = P[o + 2] - t2;
        const X = x * cy + zz * sy, Z0 = -x * sy + zz * cy, Z = y * sx + Z0 * cx, k = 1 / (1 + Z * 0.25);
        const ux = hw + X * k * S, uy = hh - (y * cx - Z0 * sx) * k * S;
        SX[i] = ux; SY[i] = uy; SZ[i] = Z;
        // far points weigh less than near ones; the last point to land on a pixel gives its colour
        const a0 = Math.round(ux) - (d >> 1), b0 = Math.round(uy) - (d >> 1);
        if (a0 < 0 || b0 < 0 || a0 + d > W || b0 + d > H) continue;
        if (a0 < x0) x0 = a0; if (a0 + d > x1) x1 = a0 + d; if (b0 < y0) y0 = b0; if (b0 + d > y1) y1 = b0 + d;
        const add = Z > 0 ? near1 : near2, c = focus < 0 ? REG[i] % PAL : REG[i] === focus ? focus % PAL : 255;
        for (let b = 0; b < d; b++) {
          const row = (b0 + b) * W + a0;
          for (let q = 0; q < d; q++) {
            const p = row + q, v = acc[p];
            if (v === 0) touched[nt++] = p;
            acc[p] = v + add > 255 ? 255 : v + add; cls[p] = c;
          }
        }
      }
      for (let k = 0; k < nt; k++) { const p = touched[k], c = cls[p]; px[p] = c === 255 ? dim[acc[p]] : tint[c * 256 + acc[p]]; }
      const dot = (x, y, colour, s) => {
        const a0 = Math.round(x) - (s >> 1), b0 = Math.round(y) - (s >> 1);
        if (a0 < 0 || b0 < 0 || a0 + s > W || b0 + s > H) return;
        if (a0 < x0) x0 = a0; if (a0 + s > x1) x1 = a0 + s; if (b0 < y0) y0 = b0; if (b0 + s > y1) y1 = b0 + s;
        for (let b = 0; b < s; b++) for (let q = 0, row = (b0 + b) * W + a0; q < s; q++) { px[row + q] = colour; if (nt < touched.length) touched[nt++] = row + q; }
      };
      if (cur) for (let i = 0, o = 0; i < m; i++, o += 3) {
        const a = P[o] - cur[0], b = P[o + 1] - cur[1], c = P[o + 2] - cur[2];
        if (a * a + b * b + c * c < 0.018) dot(SX[i], SY[i], fg, d);
      }
      // the point under the pointer, larger, with its nearest articles; not amber: the marker is the only flame
      const ends = aim >= 0 && near ? near.map((p) => project(...p)) : [];
      if (aim >= 0) {
        dot(SX[aim], SY[aim], fg, d + 4); for (const q of ends) dot(q[0], q[1], fg, d + 2);
        for (const q of [[SX[aim], SY[aim]], ...ends]) {   // the lines' box too, so they are wiped next frame
          x0 = Math.max(0, Math.min(x0, Math.floor(q[0]) - 1)); x1 = Math.min(W, Math.max(x1, Math.ceil(q[0]) + 2));
          y0 = Math.max(0, Math.min(y0, Math.floor(q[1]) - 1)); y1 = Math.min(H, Math.max(y1, Math.ceil(q[1]) + 2));
        }
      }
      rect = x1 > x0 ? [x0, y0, x1, y1] : [0, 0, 0, 0];
      rx0 = Math.min(rx0, rect[0]); ry0 = Math.min(ry0, rect[1]); rx1 = Math.max(rx1, rect[2]); ry1 = Math.max(ry1, rect[3]);
      if (rx1 > rx0 && ry1 > ry0) g.putImageData(img, 0, 0, rx0, ry0, rx1 - rx0, ry1 - ry0);
      if (ends.length) {
        g.strokeStyle = line; g.lineWidth = 1;
        ends.forEach((q, j) => {
          g.globalAlpha = 0.55 - j * 0.03;
          g.beginPath(); g.moveTo(SX[aim] + 0.5, SY[aim] + 0.5); g.lineTo(q[0] + 0.5, q[1] + 0.5); g.stroke();
        });
        g.globalAlpha = 1;
      }
      for (const [i, l] of labels.entries()) {
        const q = project(...l.p);
        put(l.e, q[0], q[1], "-50%,-50%");
        l.e.hidden = q[2] < -3;
        l.e.style.opacity = focus >= 0 && focus !== i ? 0.35 : q[2] > 0.25 && !zoomed ? 0.35 : 1;
      }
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
    const local = (e) => { const r = atlas.getBoundingClientRect(); return [e.clientX - r.left, e.clientY - r.top]; };
    const nearest = (e) => {
      const [x, y] = local(e);
      const r = 14 + 2 * Math.min(6, Math.log2(z) * 1.2);
      let best = -1, bd = r * r;
      for (let i = 0; i < m; i++) {               // any point can be picked; titles for most arrive with the preview
        const dd = (SX[i] - x) ** 2 + (SY[i] - y) ** 2 + (SZ[i] > 0 ? 40 : 0);   // prefer the near side
        if (dd < bd) { bd = dd; best = i; }
      }
      return best;
    };
    const unaim = () => { dirty = true; aim = -1; near = null; if (peekCtl) peekCtl.abort(); peek.hidden = true; atlas.classList.remove("aim"); };
    const node = (t, text) => { const e = document.createElement(t); e.textContent = text; return e; };
    const show = (i, tap) => {
      const [src, title] = titles[i] || ["", "…"], p = peeks.get(ids[i]);
      peek.replaceChildren(node("b", p ? p.title : title), node("i", p ? p.source : src));
      if (p && p.lead) peek.append(node("span", p.lead));
      near = p && p.near && p.near.length ? p.near : null; dirty = true;
      peek.href = "/atlas/open?id=" + ids[i]; peek.classList.toggle("tap", tap); peek.hidden = false;
      // beside the point, flipped to stay inside the map
      const pw = peek.offsetWidth, ph = peek.offsetHeight;
      const x = SX[i] + 16 + pw > w ? SX[i] - 16 - pw : SX[i] + 16, y = Math.min(h - ph - 8, Math.max(8, SY[i] - 14));
      peek.style.transform = `translate(${Math.round(Math.max(8, x))}px,${Math.round(y)}px)`;
    };
    const point = (i, tap) => {
      if (i === aim) return;
      unaim();
      if (i < 0 || (i < T && !titles[i])) return;
      aim = i; dirty = true; atlas.classList.add("aim");
      show(i, tap);                                 // title and source at once, from the loaded titles
      const id = ids[i];
      if (peeks.has(id)) return;
      peekCtl = new AbortController();              // the opening line and the connections follow
      fetch("/api/atlas/peek?id=" + id, { signal: peekCtl.signal })
        .then((r) => (r.ok ? r.json() : null))
        .then((p) => { if (!p) return; peeks.set(id, p); if (aim === i) show(i, tap); })
        .catch(() => {});
    };

    // ---- pointers ----
    // one pointer: drag orbits; right-drag, middle-drag or shift-drag pans; a press that does not
    // move is a click. two pointers: pinch zooms around their midpoint and pans with it.
    // with a mouse the preview follows the pointer, a click opens the article and a double
    // click zooms in; by touch, a tap shows the preview and tapping the preview opens it
    const touches = new Map();
    let pinch = null, clickT = 0, lastClick = null;
    const chrome = (t) => t === tag || peek.contains(t) || zoomBox.contains(t) || labels.some((l) => l.e === t);
    atlas.addEventListener("contextmenu", (e) => { if (!chrome(e.target)) e.preventDefault(); });
    atlas.addEventListener("pointerdown", (e) => {
      if (chrome(e.target)) return;
      touches.set(e.pointerId, local(e));
      atlas.setPointerCapture(e.pointerId);
      if (touches.size === 2) {
        const [a, b] = [...touches.values()];
        pinch = { d: Math.hypot(a[0] - b[0], a[1] - b[1]), mx: (a[0] + b[0]) / 2, my: (a[1] + b[1]) / 2 };
        drag = null; unaim(); return;
      }
      drag = { x: e.clientX, y: e.clientY, lx: e.clientX, ly: e.clientY, ry, rx, moved: false, pan: e.button === 2 || e.button === 1 || e.shiftKey };
    });
    atlas.addEventListener("pointermove", (e) => {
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
      if (!drag) { if (e.pointerType === "mouse" && !chrome(e.target)) point(nearest(e), false); return; }
      const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
      if (Math.abs(dx) + Math.abs(dy) > 5 && !drag.moved) { drag.moved = true; atlas.classList.add(drag.pan ? "panning" : "turning"); unaim(); }
      if (!drag.moved) return;
      if (drag.pan) {
        const S = base * tz;
        move(-(e.clientX - drag.lx) / S, (e.clientY - drag.ly) / S); tgt.splice(0, 3, ...tt);
        drag.lx = e.clientX; drag.ly = e.clientY;
      } else { ry = drag.ry + dx * 0.007; rx = Math.max(-1.5, Math.min(1.5, drag.rx + dy * 0.007)); }
    });
    const release = (e) => {
      touches.delete(e.pointerId);
      if (pinch) { if (touches.size < 2) pinch = null; drag = null; return; }
      const was = drag; drag = null; atlas.classList.remove("turning", "panning");
      if (!was || was.moved || was.pan || e.type !== "pointerup") return;
      const [x, y] = local(e);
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
    atlas.addEventListener("pointerleave", (e) => { if (e.pointerType === "mouse") unaim(); });
    // scroll zooms toward the pointer; a trackpad pinch arrives as ctrl+wheel (Safari: gesture events)
    atlas.addEventListener("wheel", (e) => {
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
      if (e.key !== "Escape" || tz <= 1.001) return;
      if (/input|textarea/i.test(document.activeElement?.tagName || "")) return;
      reset();
    });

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
