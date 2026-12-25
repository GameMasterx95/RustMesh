const dark = () =>
  (localStorage.getItem("theme") ??
    (matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light")) === "dark";

export function applyTheme() {
  document.documentElement.dataset.theme = dark() ? "dark" : "light";
}
export function toggleTheme() {
  localStorage.setItem("theme", dark() ? "light" : "dark");
  applyTheme();
}
