// Texts of the page: i18n/{fr,en}.json, the same keys in both.

const KEY = "v5tnc.lang";
let texts = {};

export async function setLang(lang) {
  const res = await fetch(new URL(`./i18n/${lang}.json`, import.meta.url));
  texts = await res.json();
  localStorage.setItem(KEY, lang);
  document.documentElement.lang = lang;
  for (const el of document.querySelectorAll("[data-i18n]")) el.textContent = t(el.dataset.i18n);
  for (const el of document.querySelectorAll("[data-i18n-title]")) el.title = t(el.dataset.i18nTitle);
}

export function savedLang() {
  const lang = localStorage.getItem(KEY) || navigator.language.slice(0, 2);
  return lang === "en" ? "en" : "fr";
}

// A text that has no key, such as a system error, is shown as it is.
export function t(key, params = {}) {
  return (texts[key] ?? key).replace(/\{(\w+)\}/g, (m, name) => params[name] ?? m);
}
