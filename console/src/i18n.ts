import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { ApiError } from "./api";
import en from "./locales/en.json";
import es from "./locales/es.json";

export const languages = { en: "English", es: "Español" };
const saved = localStorage.getItem("language");
const guess = navigator.language.startsWith("es") ? "es" : "en";

i18n.on("languageChanged", (l) => (document.documentElement.lang = l));
void i18n.use(initReactI18next).init({
  resources: { en: { translation: en }, es: { translation: es } },
  lng: saved && saved in languages ? saved : guess,
  fallbackLng: "en",
  interpolation: { escapeValue: false },
});

export function setLanguage(l: string) {
  localStorage.setItem("language", l);
  void i18n.changeLanguage(l);
}

export function errorText(e: unknown): string {
  if (!(e instanceof ApiError)) return i18n.t("errors.internal");
  const minutes = Math.ceil((e.retryAfter ?? 60) / 60);
  return i18n.t(`errors.${e.code}`, { minutes, defaultValue: e.message });
}

export function when(date: string | null, style: "minute" | "day" = "minute"): string {
  if (!date) return i18n.t("common.never");
  return new Intl.DateTimeFormat(i18n.language, {
    dateStyle: "medium",
    timeStyle: style === "minute" ? "short" : undefined,
  }).format(new Date(date));
}

export const number = (n: number, digits = 0) =>
  new Intl.NumberFormat(i18n.language, { maximumFractionDigits: digits }).format(n);

/** Powers of 1000, like disks and network speeds are sold. */
export function bytes(n: number, perSecond = false): string {
  const units = ["B", "kB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 999.5 && i < units.length - 1) {
    n /= 1000;
    i++;
  }
  return `${number(n, n < 10 && i > 0 ? 1 : 0)} ${units[i]}${perSecond ? "/s" : ""}`;
}

export function duration(seconds: number): string {
  const [d, h, m] = [Math.floor(seconds / 86400), Math.floor(seconds / 3600) % 24, Math.floor(seconds / 60) % 60];
  return d ? `${d} d ${h} h` : h ? `${h} h ${m} min` : `${m} min`;
}
