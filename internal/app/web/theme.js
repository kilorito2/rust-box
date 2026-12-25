// Runs before the page is drawn, so it doesn't flash with another theme.
(() => {
  const root = document.documentElement, system = matchMedia("(prefers-color-scheme: dark)");
  const get = () => { const t = localStorage.getItem("rustbox-theme"); return ["light", "dark", "glass"].includes(t) ? t : "auto"; };
  const apply = () => { const t = get(); root.dataset.theme = t === "auto" ? (system.matches ? "dark" : "light") : t; };
  window.rustboxTheme = { get, set(t) { localStorage.setItem("rustbox-theme", t); apply(); } };
  system.addEventListener("change", apply);
  addEventListener("storage", apply);
  root.classList.toggle("slim", localStorage.getItem("rustbox-sidebar") === "slim");
  apply();
})();
