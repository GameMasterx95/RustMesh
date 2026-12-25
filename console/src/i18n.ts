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
