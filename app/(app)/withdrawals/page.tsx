"use client"

import { useState, type FormEvent } from "react"
import { useRouter } from "next/navigation"
import { useSignMessage } from "wagmi"
import { PageHeader } from "@/components/app/PageHeader"
import { Button } from "@/components/ui/button"
import { Card, CardContent } from "@/components/ui/card"
import { useStellarWallet } from "@/contexts/StellarWalletContext"
import { useWallet } from "@/contexts/WalletContext"
import {
  createWithdrawal,
  requestWithdrawalChallenge,
  type WithdrawalRequest,
  type WithdrawalSignatureProof,
} from "@/lib/api-client"

const ASSET_DECIMALS: Record<string, number> = {
  USDC: 7,
  ETH: 18,
  BTC: 8,
  XLM: 7,
}

const ASSET_CHAINS: Record<string, string[]> = {
  USDC: ["base", "stellar"],
  ETH: ["base"],
  BTC: ["bitcoin"],
  XLM: ["stellar"],
}

function toMinorUnits(value: string, decimals: number, allowZero: boolean): number {
  const match = /^(\d+)(?:\.(\d*))?$/.exec(value.trim())
  if (!match || (match[2]?.length ?? 0) > decimals) {
    throw new Error(`Enter an amount with no more than ${decimals} decimal places.`)
  }
  const scale = 10n ** BigInt(decimals)
  const fraction = (match[2] ?? "").padEnd(decimals, "0")
  const minor = BigInt(match[1]) * scale + BigInt(fraction || "0")
  if (minor < 0n || (!allowZero && minor === 0n)) {
    throw new Error(allowZero ? "The fee cannot be negative." : "The amount must be greater than zero.")
  }
  if (minor > BigInt(Number.MAX_SAFE_INTEGER)) {
    throw new Error("The amount is too large to submit safely.")
  }
  return Number(minor)
}

export default function WithdrawPage() {
  const router = useRouter()
  const { evmAddress } = useWallet()
  const stellar = useStellarWallet()
  const { signMessageAsync } = useSignMessage()
  const [asset, setAsset] = useState("USDC")
  const [chain, setChain] = useState("base")
  const [amount, setAmount] = useState("")
  const [estimatedFee, setEstimatedFee] = useState("0")
  const [destination, setDestination] = useState("")
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const updateAsset = (nextAsset: string) => {
    setAsset(nextAsset)
    if (!ASSET_CHAINS[nextAsset].includes(chain)) setChain(ASSET_CHAINS[nextAsset][0])
  }

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    setError(null)
    setSubmitting(true)

    try {
      const request: WithdrawalRequest = {
        amount: toMinorUnits(amount, ASSET_DECIMALS[asset], false),
        estimated_network_fee: toMinorUnits(estimatedFee, ASSET_DECIMALS[asset], true),
        destination: destination.trim(),
        asset,
        chain,
      }

      const challenge = await requestWithdrawalChallenge(request)
      let proof: WithdrawalSignatureProof | undefined
      if (challenge.requires_signature) {
        if (!challenge.nonce || !challenge.wallet) {
          throw new Error("The API returned an incomplete withdrawal challenge.")
        }
        if (challenge.message) {
          if (!evmAddress || evmAddress.toLowerCase() !== challenge.wallet.toLowerCase()) {
            throw new Error("Connect the EVM wallet used to sign in, then try again.")
          }
          proof = {
            nonce: challenge.nonce,
            signature: await signMessageAsync({ message: challenge.message }),
          }
        } else if (challenge.transaction && challenge.network_passphrase) {
          if (!stellar.stellarAddress || stellar.stellarAddress !== challenge.wallet) {
            throw new Error("Connect the Stellar wallet used to sign in, then try again.")
          }
          proof = {
            nonce: challenge.nonce,
            transaction: await stellar.signStellarChallenge(
              challenge.transaction,
              challenge.network_passphrase
            ),
          }
        } else {
          throw new Error("The API returned an unsupported withdrawal challenge.")
        }
      }

      const withdrawal = await createWithdrawal(request, proof)
      router.push(`/withdrawals/${withdrawal.id}`)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not create the withdrawal.")
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <div className="mx-auto max-w-lg">
      <PageHeader
        title="Withdraw"
        description="Withdraw funds to an external wallet. Large withdrawals need a fresh signature from your sign-in wallet."
      />
      <Card>
        <CardContent className="p-6">
          <form className="space-y-4" onSubmit={(event) => void submit(event)}>
            <label className="block space-y-1.5 text-sm font-medium">
              Asset
              <select
                className="h-10 w-full rounded-md border border-input bg-background px-3 text-sm"
                value={asset}
                onChange={(event) => updateAsset(event.target.value)}
              >
                {Object.keys(ASSET_DECIMALS).map((symbol) => (
                  <option key={symbol} value={symbol}>{symbol}</option>
                ))}
              </select>
            </label>

            <label className="block space-y-1.5 text-sm font-medium">
              Network
              <select
                className="h-10 w-full rounded-md border border-input bg-background px-3 text-sm"
                value={chain}
                onChange={(event) => setChain(event.target.value)}
              >
                {ASSET_CHAINS[asset].map((network) => (
                  <option key={network} value={network}>{network}</option>
                ))}
              </select>
            </label>

            <label className="block space-y-1.5 text-sm font-medium">
              Amount ({asset})
              <input
                className="h-10 w-full rounded-md border border-input bg-background px-3 text-sm"
                inputMode="decimal"
                required
                value={amount}
                onChange={(event) => setAmount(event.target.value)}
              />
            </label>

            <label className="block space-y-1.5 text-sm font-medium">
              Estimated network fee ({asset})
              <input
                className="h-10 w-full rounded-md border border-input bg-background px-3 text-sm"
                inputMode="decimal"
                required
                value={estimatedFee}
                onChange={(event) => setEstimatedFee(event.target.value)}
              />
            </label>

            <label className="block space-y-1.5 text-sm font-medium">
              Destination address
              <input
                className="h-10 w-full rounded-md border border-input bg-background px-3 text-sm"
                autoComplete="off"
                required
                value={destination}
                onChange={(event) => setDestination(event.target.value)}
              />
            </label>

            {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
            <Button className="w-full" type="submit" disabled={submitting}>
              {submitting ? "Confirming withdrawal…" : "Withdraw"}
            </Button>
          </form>
        </CardContent>
      </Card>
    </div>
  )
}
