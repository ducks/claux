(() => {
  const key = document.currentScript.dataset.key || "gpd:scheme";
  const root = document.documentElement;
  const system = matchMedia("(prefers-color-scheme: dark)");
  function read() {
    try {
      const value = localStorage.getItem(key);
      if (value === "dark" || value === "light") return value;
    } catch {}
    return null;
  }
  let choice = read();
  function paint() {
    const dark = (choice || (system.matches ? "dark" : "light")) === "dark";
    root.dataset.scheme = dark ? "dark" : "light";
    const button = document.getElementById("scheme");
    if (!button) return;
    button.hidden = false;
    button.setAttribute(
      "aria-label",
      dark ? "Use light mode" : "Use dark mode",
    );
    const label = button.querySelector("span");
    if (label) label.textContent = dark ? "Light" : "Dark";
    const reset = document.getElementById("system");
    if (reset) {
      reset.hidden = !choice;
      reset.textContent = "Use system theme";
    }
  }
  function change(value) {
    choice = value;
    try {
      if (value) localStorage.setItem(key, value);
      else localStorage.removeItem(key);
    } catch {}
    paint();
  }
  paint();
  system.addEventListener("change", paint);
  addEventListener("storage", () => {
    choice = read();
    paint();
  });
  addEventListener("pageshow", (event) => {
    if (event.persisted) {
      choice = read();
      paint();
    }
  });
  addEventListener("DOMContentLoaded", () => {
    paint();
    document.getElementById("scheme").onclick = () =>
      change(root.dataset.scheme === "dark" ? "light" : "dark");
    document
      .getElementById("system")
      ?.addEventListener("click", () => change(null));
    const skip = document.querySelector(".skip");
    skip.hidden = false;
    skip.onclick = () => document.querySelector("main").focus();
  });
})();
