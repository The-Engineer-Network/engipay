/**
 * Small i18n layer for the App Router.
 *
 * Messages live as JSON files under `messages/` (one per locale). This module
 * exposes the locale list, the messages themselves, and helpers to read a
 * (possibly nested) key and to format numbers and dates per locale.
 *
 * No external i18n dependency is used, so the setup stays inside `lib/`.
 */
export type Locale = "en" | "fr" | "pcm"

export const locales = ["en", "fr", "pcm"] as const

export const defaultLocale: Locale = "en"

export const localeLabels: Record<Locale, string> = {
  en: "English",
  fr: "Français",
  pcm: "Naijá (Pidgin)",
}

/** BCP-47 tags used for `Intl` formatting. */
export const localeTags: Record<Locale, string> = {
  en: "en-NG",
  fr: "fr-FR",
  pcm: "en-NG",
}

import enMessages from "../../messages/en.json" with { type: "json" }
import frMessages from "../../messages/fr.json" with { type: "json" }
import pcmMessages from "../../messages/pcm.json" with { type: "json" }

export const messages: Record<Locale, Record<string, unknown>> = {
  en: enMessages as Record<string, unknown>,
  fr: frMessages as Record<string, unknown>,
  pcm: pcmMessages as Record<string, unknown>,
}

export function isLocale(value: unknown): value is Locale {
  return typeof value === "string" && (locales as readonly string[]).includes(value)
}

/** Read a nested key such as "dashboard.actions.send" from a message tree. */
export function getMessage(tree: unknown, key: string): string | undefined {
  const parts = key.split(".")
  let current: unknown = tree
  for (const part of parts) {
    if (current && typeof current === "object" && part in (current as Record<string, unknown>)) {
      current = (current as Record<string, unknown>)[part]
    } else {
      return undefined
    }
  }
  return typeof current === "string" ? current : undefined
}

/** Replace `{name}` placeholders with the supplied params. */
export function interpolate(template: string, params?: Record<string, string | number>): string {
  if (!params) return template
  return template.replace(/\{(\w+)\}/g, (_match, name: string) => {
    const value = params[name]
    return value === undefined ? `{${name}}` : String(value)
  })
}

export function tFor(locale: Locale, key: string, params?: Record<string, string | number>): string {
  const value = getMessage(messages[locale], key) ?? getMessage(messages.en, key)
  if (value === undefined) return key
  return interpolate(value, params)
}

/** Flatten a message tree into a sorted list of dotted keys. */
export function flattenKeys(tree: unknown, prefix = ""): string[] {
  if (!tree || typeof tree !== "object" || Array.isArray(tree)) {
    return prefix ? [prefix] : []
  }
  const entries = Object.entries(tree as Record<string, unknown>)
  if (entries.length === 0) return prefix ? [prefix] : []
  const result: string[] = []
  for (const [k, v] of entries) {
    const next = prefix ? `${prefix}.${k}` : k
    if (v && typeof v === "object" && !Array.isArray(v)) {
      result.push(...flattenKeys(v, next))
    } else {
      result.push(next)
    }
  }
  return result
}

export function formatNumber(locale: Locale, value: number, options?: Intl.NumberFormatOptions): string {
  return new Intl.NumberFormat(localeTags[locale], options).format(value)
}

export function formatDate(locale: Locale, value: Date | number | string, options?: Intl.DateTimeFormatOptions): string {
  const date = value instanceof Date ? value : new Date(value)
  return new Intl.DateTimeFormat(localeTags[locale], options).format(date)
}
