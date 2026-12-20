// Appearance: System / Light / Dark, like the app's setting. Loaded as a
// plain (blocking) script in <head> on every page, so the stored choice is on
// <html> before the first paint and there is no flash of the wrong theme.
//
// "system" (the default) leaves data-theme off and lets prefers-color-scheme
// decide (tokens.css); "light" / "dark" pin it. Stored per browser.
(function () {
  var KEY = "gideon.theme";
  function get() {
    try {
      var v = localStorage.getItem(KEY);
      return v === "light" || v === "dark" ? v : "system";
    } catch (e) {
      return "system";
    }
  }
  function apply(v) {
    if (v === "light" || v === "dark") document.documentElement.setAttribute("data-theme", v);
    else document.documentElement.removeAttribute("data-theme");
  }
  function set(v) {
    try {
      if (v === "light" || v === "dark") localStorage.setItem(KEY, v);
      else localStorage.setItem(KEY, "system");
    } catch (e) {}
    apply(get());
  }
  apply(get());
  window.gideonTheme = { get: get, set: set };
})();
