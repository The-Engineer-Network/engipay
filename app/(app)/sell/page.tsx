"use client"

import { PageHeader } from "@/components/app/PageHeader"
import { NairaAnchorRamp } from "@/components/naira/NairaAnchorRamp"
import { SellFlow } from "@/components/sell/SellFlow"
import { useUserCountry } from "@/lib/hooks/useUserCountry"
import { getCountryConfig, isSellSupported } from "@/lib/countries"

export default function SellPage() {
  const { country, isLoading } = useUserCountry()
  const config = getCountryConfig(country)

  if (isLoading) {
    return (
      <div className="mx-auto max-w-lg space-y-6">
        <PageHeader
          title="Sell crypto"
          description="Convert crypto to your local currency."
        />
        <div className="rounded-xl border border-gray-200 bg-white p-6 text-sm text-gray-500">
          Loading your country settings…
        </div>
      </div>
    )
  }

  if (!isSellSupported(country)) {
    return (
      <div className="mx-auto max-w-lg space-y-6">
        <PageHeader
          title="Sell crypto"
          description="Convert crypto to your local currency."
        />
        <div className="rounded-xl border border-amber-200 bg-amber-50 p-6">
          <h2 className="text-base font-semibold text-amber-900">
            Selling is not available in your country yet
          </h2>
          <p className="mt-2 text-sm text-amber-800">
            Crypto-to-fiat payouts are currently only supported in Nigeria, Ghana and Kenya.
            Update your country in Settings if this looks wrong.
          </p>
        </div>
      </div>
    )
  }

  if (country === "NG") {
    return (
      <div className="mx-auto max-w-lg space-y-6">
        <PageHeader
          title="Sell for Naira"
          description="Convert crypto to Naira, paid directly into your Nigerian bank account via Stellar SEP-24 Anchor."
        />

        <NairaAnchorRamp defaultTab="withdraw" />
      </div>
    )
  }

  return (
    <div className="mx-auto max-w-lg space-y-6">
      <PageHeader
        title={`Sell for ${config.currencyName}`}
        description={`Convert crypto to ${config.currencyName}, paid out to your ${config.name} bank account or mobile money wallet.`}
      />

      <SellFlow country={country} />
    </div>
  )
}