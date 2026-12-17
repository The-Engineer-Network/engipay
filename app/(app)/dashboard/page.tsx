"use client"

import Link from "next/link"
import {
  ArrowUpRight,
  ArrowDownLeft,
  QrCode,
  ArrowLeftRight,
  Receipt,
  ChevronRight,
} from "lucide-react"
import { BalanceHero } from "@/components/app/BalanceHero"
import { AssetList } from "@/components/app/AssetList"
import { Reveal } from "@/components/marketing/Reveal"
import { useWallet } from "@/contexts/WalletContext"
import { useTranslations } from "@/components/I18nProvider"

/**
 * The four things people do between funding and cashing out. Adding money and
 * cashing out live on the balance card above, so they are not repeated here.
 */
export default function HomePage() {
  const { balances, isLoadingBalances } = useWallet()
  const t = useTranslations()

  const ACTIONS = [
    {
      href: "/send",
      label: t("dashboard.actions.send"),
      description: t("dashboard.actions.sendDesc"),
      icon: ArrowUpRight,
    },
    {
      href: "/receive",
      label: t("dashboard.actions.receive"),
      description: t("dashboard.actions.receiveDesc"),
      icon: ArrowDownLeft,
    },
    {
      href: "/scan",
      label: t("dashboard.actions.scan"),
      description: t("dashboard.actions.scanDesc"),
      icon: QrCode,
    },
    {
      href: "/convert",
      label: t("dashboard.actions.convert"),
      description: t("dashboard.actions.convertDesc"),
      icon: ArrowLeftRight,
    },
  ] as const

  return (
    <div className="mx-auto max-w-3xl space-y-8">
      <Reveal variant="scale">
        <BalanceHero />
      </Reveal>

      <Reveal delay={60}>
        <section aria-labelledby="actions-heading">
          <h2 id="actions-heading" className="sr-only">
            {t("dashboard.quickActions")}
          </h2>

          <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
            {ACTIONS.map(({ href, label, description, icon: Icon }) => (
              <Link
                key={href}
                href={href}
                className="lift-card shine glass-panel group flex flex-col items-start gap-3 p-4 text-left"
              >
                <span className="flex h-10 w-10 items-center justify-center rounded-xl bg-primary/15 text-primary transition-colors group-hover:bg-primary/25">
                  <Icon className="h-5 w-5" aria-hidden="true" />
                </span>
                <span>
                  <span className="block text-sm font-semibold">{label}</span>
                  <span className="block text-xs text-muted-foreground">{description}</span>
                </span>
              </Link>
            ))}
          </div>
        </section>
      </Reveal>

      <Reveal delay={120}>
        <section aria-labelledby="assets-heading">
          <h2 id="assets-heading" className="mb-4 text-base font-semibold tracking-tight">
            {t("dashboard.assetsHeading")}
          </h2>
          <AssetList balances={balances} isLoading={isLoadingBalances} />
        </section>
      </Reveal>

      <Reveal delay={180}>
        <section aria-labelledby="activity-heading">
          <div className="mb-4 flex items-center justify-between gap-4">
            <h2 id="activity-heading" className="text-base font-semibold tracking-tight">
              {t("dashboard.recentActivity")}
            </h2>
            <Link
              href="/activity"
              className="flex items-center gap-1 text-sm text-primary transition-opacity hover:opacity-80"
            >
              {t("dashboard.seeAll")}
              <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
            </Link>
          </div>

          <div className="glass-panel flex flex-col items-center gap-3 p-10 text-center">
            <span className="flex h-11 w-11 items-center justify-center rounded-full bg-muted text-muted-foreground">
              <Receipt className="h-5 w-5" aria-hidden="true" />
            </span>
            <p className="text-sm font-medium">{t("dashboard.noActivity")}</p>
            <p className="max-w-xs text-xs leading-relaxed text-muted-foreground">
              {t("dashboard.noActivityDesc")}
            </p>
          </div>
        </section>
      </Reveal>
    </div>
  )
}
