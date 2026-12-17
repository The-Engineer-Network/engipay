"use client"

import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react"
import {
  defaultLocale,
  isLocale,
  localeLabels,
  localeTags,
  messages,
  tFor,
  type Locale,
} from "@/lib/i18n"

interface I18nContextValue {
  locale: Locale
  setLocale: (locale: Locale) => void
  t: (key: string, params?: Record<string, string | number>) => string
  formatNumber: (value: number, options?: Intl.NumberFormatOptions) => string
  formatDate: (value: Date | number | string, options?: Intl.DateTimeFormatOptions) => string
  localeLabels: Record<Locale, string>
}

const I18nContext = createContext<I18nContextValue | null>(null)

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(defaultLocale)

  useEffect(() => {
    try {
      const saved = window.localStorage.getItem("engipay-locale")
      if (isLocale(saved)) setLocaleState(saved)
    } catch {
      // ignore storage errors
    }
  }, [])

  useEffect(() => {
    try {
      document.documentElement.lang = locale
    } catch {
      // ignore
    }
  }, [locale])

  const setLocale = useCallback((next: Locale) => {
    setLocaleState(next)
    try {
      window.localStorage.setItem("engipay-locale", next)
    } catch {
      // ignore
    }
  }, [])

  const value: I18nContextValue = {
    locale,
    setLocale,
    t: (key, params) => tFor(locale, key, params),
    formatNumber: (value, options) =>
      new Intl.NumberFormat(localeTags[locale], options).format(value),
    formatDate: (value, options) =>
      new Intl.DateTimeFormat(localeTags[locale], options).format(
        value instanceof Date ? value : new Date(value)
      ),
    localeLabels,
  }

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>
}

export function useI18n() {
  const ctx = useContext(I18nContext)
  if (!ctx) throw new Error("useI18n must be used inside I18nProvider")
  return ctx
}

export function useTranslations() {
  return useI18n().t
}
