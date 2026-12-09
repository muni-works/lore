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
