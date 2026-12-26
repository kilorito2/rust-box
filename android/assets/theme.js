// Runs before the page is drawn, so it doesn't flash with another theme.
(() => {
  const root = document.documentElement, system = matchMedia("(prefers-color-scheme: dark)");
  const get = () => { const t = localStorage.getItem("theme"); return ["light", "dark", "glass"].includes(t) ? t : "auto"; };
  const apply = () => {
    const t = get();
    root.dataset.theme = t === "auto" ? (system.matches ? "dark" : "light") : t;
    window.Host?.call(0, "app.bars", JSON.stringify({ isLight: root.dataset.theme === "light" }));
  };
  window.theme = { get, set(t) { localStorage.setItem("theme", t); apply(); } };
  // How much the system bars take, in CSS pixels.
  window.insets = (top, bottom, keyboard) => { document.body?.classList.toggle("keyboard", keyboard); root.style.setProperty("--top", top + "px"); root.style.setProperty("--bottom", bottom + "px"); };
  system.addEventListener("change", apply);
  apply();
})();
