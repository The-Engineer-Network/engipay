"use client"

import { PageHeader } from "@/components/app/PageHeader"
import { PendingServiceNote } from "@/components/app/PendingServiceNote"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card"
import { Button } from "@/components/ui/button"
import { useToast } from "@/hooks/use-toast"
import { Copy } from "lucide-react"
import { useWallet } from "@/contexts/WalletContext"
import { useStellarWallet } from "@/contexts/StellarWalletContext"
import { stellarNetwork } from "@/lib/stellar"
import { activeChain } from "@/lib/wagmi"
import { shortenAddress } from "@/lib/payment-uri"
import { useI18n } from "@/components/I18nProvider"
import type { Locale } from "@/lib/i18n"

export default function SettingsPage() {
  const { evmAddress: walletAddress, walletName, disconnectWallet, connectWallet } = useWallet()
  const { stellarAddress, stellarWalletName, networkMismatch, disconnectStellar } = useStellarWallet()
  const { toast } = useToast()
  const { locale, setLocale, t, localeLabels } = useI18n()

  const copyAddress = async (address: string | null = walletAddress) => {
    if (!address) return
    try {
      await navigator.clipboard.writeText(address)
      toast({ title: t("settings.addressCopied") })
    } catch {
      toast({ title: t("settings.couldNotCopyAddress"), variant: "destructive" })
    }
  }

  return (
    <div className="mx-auto max-w-2xl space-y-6">
      <PageHeader title={t("settings.title")} />

      <Card>
        <CardHeader>
          <CardTitle className="text-base">{t("settings.language")}</CardTitle>
        </CardHeader>
        <CardContent className="space-y-3">
          <p className="text-sm text-muted-foreground">{t("settings.languageDesc")}</p>
          <div className="flex flex-wrap gap-2">
            {(Object.keys(localeLabels) as Locale[]).map((code) => (
              <Button
                key={code}
                type="button"
                variant={locale === code ? "default" : "outline"}
                className="rounded-full"
                onClick={() => setLocale(code)}
              >
                {localeLabels[code]}
              </Button>
            ))}
          </div>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle className="text-base">{t("settings.walletCard")}</CardTitle>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex items-center justify-between gap-4">
            <span className="text-sm text-muted-foreground">{t("settings.connectedWith")}</span>
            <span className="text-sm font-medium">{walletAddress ? walletName ?? "—" : "—"}</span>
          </div>

          <div className="flex items-center justify-between gap-4">
            <span className="text-sm text-muted-foreground">{t("settings.address")}</span>
            {walletAddress ? (
              <button
                type="button"
                onClick={() => copyAddress()}
                className="flex items-center gap-2 font-mono text-sm transition-colors hover:text-primary"
              >
                {shortenAddress(walletAddress, 8, 6)}
                <Copy className="h-3.5 w-3.5" aria-hidden="true" />
              </button>
            ) : (
              <span className="text-sm">—</span>
            )}
          </div>

          <div className="flex items-center justify-between gap-4">
            <span className="text-sm text-muted-foreground">{t("settings.network")}</span>
            <span className="text-sm font-medium">{activeChain.name}</span>
          </div>

          <Button variant="outline" className="w-full" onClick={disconnectWallet}>
            {t("settings.disconnectWallet")}
          </Button>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle className="text-base">{t("settings.stellarWalletCard")}</CardTitle>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex items-center justify-between gap-4">
            <span className="text-sm text-muted-foreground">{t("settings.address")}</span>
            {stellarAddress ? (
              <button
                type="button"
                onClick={() => copyAddress(stellarAddress)}
                className="flex items-center gap-2 font-mono text-sm transition-colors hover:text-primary"
              >
                {shortenAddress(stellarAddress, 8, 6)}
                <Copy className="h-3.5 w-3.5" aria-hidden="true" />
              </button>
            ) : (
              <span className="text-sm">{t("settings.notConnected")}</span>
            )}
          </div>

          <div className="flex items-center justify-between gap-4">
            <span className="text-sm text-muted-foreground">{t("settings.network")}</span>
            <span className="text-sm font-medium">{stellarNetwork.label}</span>
          </div>

          {networkMismatch && <p className="text-sm text-warning">{networkMismatch}</p>}

          {stellarAddress ? (
            <Button variant="outline" className="w-full" onClick={disconnectStellar}>
              {t("settings.disconnectStellar", { name: stellarWalletName ?? "Stellar wallet" })}
            </Button>
          ) : (
            <Button variant="outline" className="w-full" onClick={connectWallet}>
              {t("settings.connectStellar")}
            </Button>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle className="text-base">{t("settings.accountCard")}</CardTitle>
        </CardHeader>
        <CardContent className="space-y-4">
          <PendingServiceNote>
            {t("settings.accountNote")}
          </PendingServiceNote>
        </CardContent>
      </Card>
    </div>
  )
}
