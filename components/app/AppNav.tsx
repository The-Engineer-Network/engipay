"use client"

import Link from "next/link"
import { usePathname } from "next/navigation"
import { Home, Receipt, Settings, Store } from "lucide-react"
import { cn } from "@/lib/utils"
import { useTranslations } from "@/components/I18nProvider"

/**
 * Main navigation links across the application.
 */
const LINKS = [
  { href: "/dashboard", label: "Home", icon: Home },
  { href: "/pos", label: "POS Counter", icon: Store },
  { href: "/activity", label: "Activity", icon: Receipt },
  { href: "/settings", label: "Settings", icon: Settings },
] as const

export function AppNav() {
  const pathname = usePathname()
  const t = useTranslations()

  const LINKS = [
    { href: "/dashboard", label: t("nav.home"), icon: Home },
    { href: "/activity", label: t("nav.activity"), icon: Receipt },
    { href: "/settings", label: t("nav.settings"), icon: Settings },
  ] as const

  return (
    <nav
      aria-label="Main"
      className="hidden border-b border-border bg-background/80 backdrop-blur md:block"
    >
      <div className="container">
        <ul className="-mb-px flex gap-1">
          {LINKS.map(({ href, label, icon: Icon }) => {
            const isActive = pathname === href
            return (
              <li key={href}>
                <Link
                  href={href}
                  aria-current={isActive ? "page" : undefined}
                  className={cn(
                    "flex items-center gap-2 whitespace-nowrap border-b-2 px-3 py-3.5 text-sm font-medium transition-colors",
                    "hover:text-foreground focus-visible:outline-none",
                    isActive
                      ? "border-primary text-primary"
                      : "border-transparent text-muted-foreground"
                  )}
                >
                  <Icon className="h-4 w-4" aria-hidden="true" />
                  <span>{label}</span>
                </Link>
              </li>
            )
          })}
        </ul>
      </div>
    </nav>
  )
}
