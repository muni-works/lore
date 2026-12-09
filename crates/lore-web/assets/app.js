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
