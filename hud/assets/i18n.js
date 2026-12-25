// Shared by every HUD page. `window.__I18N__` is injected by the host as
// {locale, messages}. English is the fallback; a missing key renders as itself.
(function () {
  const I18N = window.__I18N__ || { locale: 'en', messages: {} }
  const fill = (text, params) =>
    params ? text.replace(/\{(\w+)\}/g, (m, k) => (k in params ? String(params[k]) : m)) : text
  function t(key, params) {
    let value = I18N.messages[key]
    if (Array.isArray(value)) value = value[0]
    return typeof value === 'string' ? fill(value, params) : key
  }
  // Phrase pools (arrays) let speech vary naturally per language.
  function tList(key, params) {
    const value = I18N.messages[key]
    const list = Array.isArray(value) ? value : typeof value === 'string' ? [value] : []
    return list.map((item) => fill(item, params))
  }
  function applyI18n(root) {
    const scope = root || document
    for (const el of scope.querySelectorAll('[data-i18n]')) el.textContent = t(el.dataset.i18n)
    for (const attr of ['title', 'placeholder', 'aria-label']) {
      for (const el of scope.querySelectorAll(`[data-i18n-${attr}]`)) {
        el.setAttribute(attr, t(el.getAttribute(`data-i18n-${attr}`)))
      }
    }
  }
  window.t = t
  window.tList = tList
  window.applyI18n = applyI18n
  window.i18nLocale = I18N.locale
  document.documentElement.lang = I18N.locale
  applyI18n()
})()
