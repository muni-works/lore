// "/" focuses search; TOC highlights the section in view.
document.addEventListener("keydown", (e) => {
  if (e.key !== "/" || /input|textarea/i.test(document.activeElement?.tagName || "")) return;
  const i = document.querySelector(".search input");
  if (i) { e.preventDefault(); i.focus(); i.select(); }
});
const links = [...document.querySelectorAll(".toc a")];
if (links.length && "IntersectionObserver" in window) {
  const byId = new Map(links.map((a) => [a.getAttribute("href").slice(1), a]));
  const vis = new Set();
  const io = new IntersectionObserver((es) => {
    for (const e of es) e.isIntersecting ? vis.add(e.target.id) : vis.delete(e.target.id);
    const first = [...byId.keys()].find((id) => vis.has(id));
    if (!first) return;
    links.forEach((a) => a.classList.toggle("active", a === byId.get(first)));
  }, { rootMargin: "-64px 0px -60% 0px" });
  byId.forEach((_, id) => { const h = document.getElementById(id); if (h) io.observe(h); });
}

// landing page: cycle real leveled articles under the search box; live
// suggestions take their place as soon as someone types.
(() => {
  const home = document.querySelector("main.home");
  if (!home) return;
  const input = document.getElementById("home-q");
  const list = document.getElementById("suggest");
  const demo = document.getElementById("demo");
  let demos = [];
  try { demos = JSON.parse(document.getElementById("demo-data").textContent); } catch {}

  if (demo && demos.length) {
    const level = document.getElementById("demo-level");
    const text = document.getElementById("demo-text");
    const dots = document.getElementById("demo-dots");
    let di = 0, li = 0;
    const show = () => {
      const d = demos[di];
      input.placeholder = d.title;
      demo.href = "/article/" + d.slug;
      level.textContent = d.levels[li][0];
      text.textContent = d.levels[li][1];
      dots.replaceChildren(...d.levels.map((_, i) => {
        const el = document.createElement("i");
        if (i === li) el.className = "on";
        return el;
      }));
    };
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (!still) setInterval(() => {
      if (home.classList.contains("typing") || document.hidden) return;
      li++;
      if (li >= demos[di].levels.length) { li = 0; di = (di + 1) % demos.length; }
      demo.classList.add("fading");
      setTimeout(() => { show(); demo.classList.remove("fading"); }, 450);
    }, 3600);
  }

  let timer = 0, seq = 0;
  const render = (q, items) => {
    list.replaceChildren(...items.map((it) => {
      const li = document.createElement("li");
      const a = document.createElement("a");
      a.href = "/article/" + encodeURIComponent(it.slug);
      const t = document.createElement("span");
      t.className = "sg-title"; t.textContent = it.title;
      const l = document.createElement("span");
      l.className = "sg-lead"; l.textContent = it.lead;
      a.append(t, l); li.append(a);
      return li;
    }));
    const li = document.createElement("li");
    li.className = "sg-all";
    const a = document.createElement("a");
    a.href = "/search?q=" + encodeURIComponent(q);
    a.textContent = "Search everything for “" + q + "” ↵";
    li.append(a); list.append(li);
    list.hidden = false;
  };
  input.addEventListener("input", () => {
    const q = input.value.trim();
    clearTimeout(timer);
    if (!q) { home.classList.remove("typing"); list.hidden = true; list.replaceChildren(); return; }
    home.classList.add("typing");
    const mine = ++seq;
    timer = setTimeout(async () => {
      try {
        const r = await fetch("/api/suggest?q=" + encodeURIComponent(q));
        const items = await r.json();
        if (mine === seq && input.value.trim() === q) render(q, items);
      } catch {}
    }, 140);
  });
  // arrow keys move between the box and the suggestions
  home.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const links = [...list.querySelectorAll("a")];
    if (!links.length) return;
    const i = links.indexOf(document.activeElement);
    const next = e.key === "ArrowDown" ? i + 1 : i - 1;
    e.preventDefault();
    if (next < 0) input.focus(); else if (next < links.length) links[next].focus();
  });
})();
