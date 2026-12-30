// FerroSurf: apply <meta name="color-scheme"> as the root color-scheme (Servo ignores it in
// CSS). The rule goes first in <head>, so any color-scheme the page sets in CSS still wins.
(() => {
  "use strict";
  const apply = () => {
    const head = document.head;
    if (!head) return;
    let value = null;
    for (const meta of document.querySelectorAll("meta[name][content]")) {
      if (meta.getAttribute("name").trim().toLowerCase() !== "color-scheme") continue;
      const content = meta.getAttribute("content").trim();
      if (content && /^[a-z\s-]+$/i.test(content)) {
        value = content;
        break;
      }
    }
    // Light is already the default (FerroSurf's user stylesheet).
    if (!value || !/(^|\s)dark(\s|$)/i.test(value)) return;
    const style = document.createElement("style");
    style.textContent = ":root { color-scheme: " + value + "; }";
    head.insertBefore(style, head.firstChild);
  };
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", apply, { once: true });
  } else {
    apply();
  }
})();
