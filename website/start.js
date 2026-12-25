/*
 * Runs before the first paint, so that neither the wrong appearance nor the wrong language flashes.
 * Both follow the system until the visitor chooses something else.
 */
(() => {
  const root = document.documentElement;

  const read = (key) => {
    try {
      return localStorage.getItem(key);
    } catch {
      // Storage can be blocked; the system decides then
      return null;
    }
  };

  const appearance = read("gitxium-theme");
  if (appearance === "light" || appearance === "dark") {
    root.dataset.theme = appearance;
  }

  // The address carries the choice when it could not be stored
  const asked = new URLSearchParams(location.search).get("lang") ?? read("gitxium-language");
  const choice = asked === "zh" || asked === "en" ? asked : "system";
  root.dataset.language = choice;

  const shown = root.lang === "en" ? "en" : "zh";
  const system = /^zh\b/i.test(navigator.languages?.[0] ?? navigator.language ?? "") ? "zh" : "en";
  const wanted = choice === "system" ? system : choice;
  // Search engines have to find both pages where they are
  if (wanted !== shown && !/bot|crawl|spider|slurp/i.test(navigator.userAgent)) {
    location.replace(new URL(shown === "en" ? "../" : "en/", location.href).href.split(/[?#]/)[0] + location.search + location.hash);
  }
})();
