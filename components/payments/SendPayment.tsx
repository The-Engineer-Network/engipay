"use client"

import { useState, useEffect } from "react"
import Link from "next/link"
import { useAccount, useBalance, useEstimateGas, useEstimateFeesPerGas, useSendTransaction, useWriteContract, useWaitForTransactionReceipt } from "wagmi"
import { encodeFunctionData, formatEther, isAddress, type Address } from "viem"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { useToast } from "@/hooks/use-toast"
import { Loader } from "@/components/ui/loader"
import { useTranslations } from "@/components/I18nProvider"
import { ExternalLink, CheckCircle2, QrCode, ClipboardPaste } from "lucide-react"
import { TRACKED_TOKENS, ERC20_ABI } from "@/lib/tokens"
import { activeChain } from "@/lib/wagmi"
import { useWallet } from "@/contexts/WalletContext"
import { cn } from "@/lib/utils"
import { validateSendAmount } from "@/lib/amountValidation"
import { broadcastPosPayment } from "@/lib/pos"
import { SendStatusAnnouncement } from "@/components/payments/SendStatusAnnouncement"
import { getSendStatusAnnouncement, type SendPhase } from "@/lib/sendStatus"
import {
  FALLBACK_NATIVE_GAS,
  FALLBACK_TOKEN_GAS,
  estimateFeeWei,
  feeWarning,
  maxNativeSendable,
} from "@/lib/baseFeeEstimate"

const NATIVE = "native"

interface SendPaymentProps {
  /** Prefills the recipient, e.g. from a scanned QR code. */
  initialRecipient?: string
  /** Prefills the amount, e.g. from a payment request. */
  initialAmount?: string
  /** ERC-20 contract the request is for. Empty means the native coin. */
  initialToken?: string
}

export function SendPayment({
  initialRecipient = "",
  initialAmount = "",
  initialToken = "",
}: SendPaymentProps) {
  const { isConnected } = useAccount()
  const { balances } = useWallet()
  const { toast } = useToast()
  const t = useTranslations()

  const [recipient, setRecipient] = useState(initialRecipient)
  const [amount, setAmount] = useState(initialAmount)
  // Start on the asset the request named, so a scanned amount keeps its meaning.
  const [asset, setAsset] = useState<string>(
    () =>
      TRACKED_TOKENS.find((token) => token.address.toLowerCase() === initialToken.toLowerCase())
        ?.address ?? NATIVE
  )

  const { sendTransactionAsync, isPending: isSendingNative } = useSendTransaction()
  const { writeContractAsync, isPending: isSendingToken } = useWriteContract()
  const [txHash, setTxHash] = useState<Address | undefined>()
  const [sendError, setSendError] = useState<string | null>(null)

  const { isLoading: isConfirming, isSuccess: isConfirmed } = useWaitForTransactionReceipt({
    hash: txHash,
    query: { enabled: Boolean(txHash) },
  })

  const isBusy = isSendingNative || isSendingToken || isConfirming
  const recipientValid = recipient === "" || isAddress(recipient)

  let sendPhase: SendPhase = "idle"
  let sendDetail: string | undefined
  if (isConfirmed) {
    sendPhase = "success"
  } else if (sendError) {
    sendPhase = "error"
    sendDetail = sendError
  } else if (isBusy) {
    sendPhase = "waiting"
    sendDetail = isConfirming
      ? "Waiting for confirmation."
      : "Check your wallet to approve the request."
  }
  const sendAnnouncement = getSendStatusAnnouncement({ phase: sendPhase, detail: sendDetail })

  const selectedSymbol =
    asset === NATIVE
      ? activeChain.nativeCurrency.symbol
      : TRACKED_TOKENS.find((token) => token.address === asset)?.symbol ?? ""

  useEffect(() => {
    if (isConfirmed && txHash && recipient) {
      broadcastPosPayment({
        type: "payment_received",
        recipient,
        amount,
        asset: selectedSymbol,
        txHash,
        chain: "base",
      })
    }
  }, [isConfirmed, txHash, recipient, amount, selectedSymbol])

  // Exact balance in base units, so the check never goes through floating point.
  const selectedDecimals =
    asset === NATIVE
      ? activeChain.nativeCurrency.decimals
      : TRACKED_TOKENS.find((token) => token.address === asset)?.decimals ?? 18
  const { address: account } = useAccount()
  const { data: selectedBalance } = useBalance({
    address: account,
    token: asset === NATIVE ? undefined : (asset as Address),
  })
  const amountCheck = validateSendAmount(amount, selectedDecimals, selectedSymbol, selectedBalance?.value)
  const amountValid = amount === "" || amountCheck.ok

  // Estimated network fee. Re-runs whenever the token, amount or recipient change.
  const feeReady = amountCheck.ok && isAddress(recipient)
  const { data: ethBalance } = useBalance({ address: account })
  const { data: feeData } = useEstimateFeesPerGas()
  const { data: gasEstimate } = useEstimateGas({
    account,
    to: asset === NATIVE ? (recipient as Address) : (asset as Address),
    value: asset === NATIVE && amountCheck.ok ? amountCheck.units : undefined,
    data:
      asset === NATIVE || !amountCheck.ok
        ? undefined
        : encodeFunctionData({
            abi: ERC20_ABI,
            functionName: "transfer",
            args: [recipient as Address, amountCheck.units],
          }),
    query: { enabled: feeReady && Boolean(account) },
  })
  const feeWei = estimateFeeWei(
    gasEstimate ?? (asset === NATIVE ? FALLBACK_NATIVE_GAS : FALLBACK_TOKEN_GAS),
    feeData?.maxFeePerGas ?? 0n
  )
  const feeIssue = feeReady
    ? feeWarning({
        isNative: asset === NATIVE,
        amountWei: amountCheck.ok ? amountCheck.units : 0n,
        ethBalanceWei: ethBalance?.value ?? 0n,
        feeWei,
      })
    : null

  const heldBalance = balances.find((item) => item.symbol === selectedSymbol)?.balance

  const explorerUrl = txHash
    ? `${activeChain.blockExplorers?.default.url}/tx/${txHash}`
    : undefined

  const pasteAddress = async () => {
    try {
      const text = await navigator.clipboard.readText()
      if (text) setRecipient(text.trim())
    } catch {
      toast({
        title: t("send.couldNotReadClipboardTitle"),
        description: t("send.couldNotReadClipboardDesc"),
        variant: "destructive",
      })
    }
  }

  const handleSend = async () => {
    setSendError(null)
    if (!isConnected) {
      toast({
        title: t("send.walletNotConnectedTitle"),
        description: t("send.walletNotConnectedDesc"),
        variant: "destructive",
      })
      return
    }
    if (!isAddress(recipient)) {
      toast({
        title: t("send.invalidAddressTitle"),
        description: t("send.invalidAddressDesc"),
        variant: "destructive",
      })
      return
    }
    if (!amountCheck.ok) {
      toast({
        title: t("send.invalidAmountTitle"),
        description: t("send.invalidAmountDesc"),
        title: "Invalid amount",
        description: amountCheck.message,
        variant: "destructive",
      })
      return
    }

    try {
      let hash: Address

      if (asset === NATIVE) {
        hash = await sendTransactionAsync({
          to: recipient as Address,
          value: amountCheck.units,
        })
      } else {
        const token = TRACKED_TOKENS.find((t) => t.address === asset)
        if (!token) throw new Error(t("send.unknownToken"))
        hash = await writeContractAsync({
          address: token.address,
          abi: ERC20_ABI,
          functionName: "transfer",
          args: [recipient as Address, amountCheck.units],
        })
      }

      setTxHash(hash)
      toast({
        title: t("send.transactionSubmittedTitle"),
        description: t("send.transactionSubmittedDesc"),
      })
    } catch (error: any) {
      // Wallets throw on user rejection; that is not an error worth alarming about.
      const rejected =
        error?.name === "UserRejectedRequestError" ||
        /user rejected|denied/i.test(error?.message ?? "")
      const description = rejected
        ? "You rejected the request in your wallet."
        : error?.shortMessage || error?.message || "Something went wrong."
      setSendError(description)
      toast({
        title: rejected ? t("send.transactionCancelled") : t("send.paymentFailed"),
        description: rejected
          ? t("send.transactionCancelledDesc")
          : error?.shortMessage || error?.message || t("send.somethingWentWrong"),
        title: rejected ? "Transaction cancelled" : "Payment failed",
        description,
        variant: "destructive",
      })
    }
  }

  if (isConfirmed && txHash) {
    return (
      <div className="glass-panel p-8 text-center">
        <span className="pulse-ring mx-auto mb-5 flex h-14 w-14 items-center justify-center rounded-full bg-success/15 text-success">
          <CheckCircle2 className="h-7 w-7" aria-hidden="true" />
        </span>
        <p className="text-lg font-semibold">{t("send.paymentSent")}</p>
        <p className="mt-1.5 text-sm text-muted-foreground">
          {t("send.paymentSentDesc", { amount, symbol: selectedSymbol, chain: activeChain.name })}
        </p>
        {explorerUrl && (
          <a
            href={explorerUrl}
            target="_blank"
            rel="noopener noreferrer"
            className="mt-4 inline-flex items-center gap-1.5 text-sm text-primary hover:underline"
          >
            {t("send.viewExplorer")}
            <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
          </a>
        )}
        <Button
          variant="outline"
          className="mt-6 w-full rounded-full"
          onClick={() => {
            setTxHash(undefined)
            setRecipient("")
            setAmount("")
          }}
        >
          {t("send.sendAnother")}
        </Button>
        <SendStatusAnnouncement message={sendAnnouncement} />
      </div>
    )
  }

  return (
    <div className="glass-panel space-y-6 p-6">
      {/* Asset picker as pills: two taps fewer than a dropdown. */}
      <div className="space-y-2">
        <Label>{t("send.asset")}</Label>
        <div className="flex flex-wrap gap-2">
          {[
            { value: NATIVE, symbol: activeChain.nativeCurrency.symbol, icon: "\u{1F537}" },
            ...TRACKED_TOKENS.map((token) => ({
              value: token.address as string,
              symbol: token.symbol,
              icon: token.icon,
            })),
          ].map((option) => (
            <button
              key={option.value}
              type="button"
              onClick={() => setAsset(option.value)}
              aria-pressed={asset === option.value}
              className={cn(
                "flex items-center gap-2 rounded-full border px-4 py-2 text-sm font-medium transition-colors",
                asset === option.value
                  ? "border-primary/60 bg-primary/15 text-foreground"
                  : "border-border text-muted-foreground hover:border-primary/40 hover:text-foreground"
              )}
            >
              <span aria-hidden="true">{option.icon}</span>
              {option.symbol}
            </button>
          ))}
        </div>
      </div>

      {/* Amount, shown large because it is the number people check twice. */}
      <div className="space-y-2">
        <div className="flex items-baseline justify-between gap-4">
          <Label htmlFor="amount">{t("send.amount")}</Label>
          {heldBalance && (
            <span className="text-xs text-muted-foreground">
              {t("send.youHave", { balance: heldBalance, symbol: selectedSymbol })}
            </span>
          )}
        </div>
        <div className="relative">
          <Input
            id="amount"
            type="number"
            inputMode="decimal"
            min="0"
            step="any"
            value={amount}
            onChange={(e) => setAmount(e.target.value)}
            placeholder="0.00"
            aria-invalid={!amountValid}
            className="h-auto border-0 bg-transparent px-0 py-2 text-4xl font-semibold tabular-nums tracking-tight focus-visible:ring-0"
          />
          <span className="pointer-events-none absolute right-0 top-1/2 -translate-y-1/2 text-lg font-medium text-muted-foreground">
            {selectedSymbol}
          </span>
        </div>
        <div className="h-px bg-border" />
        {asset === NATIVE && ethBalance && (
          <button
            type="button"
            onClick={() =>
              setAmount(formatEther(maxNativeSendable(ethBalance.value, feeWei)))
            }
            className="text-xs text-primary hover:underline"
          >
            Max
          </button>
        )}
        {!amountValid && (
          <p className="text-sm text-destructive">{t("send.enterAmountGreater")}</p>
          <p className="text-sm text-destructive">{amountCheck.ok ? "" : amountCheck.message}</p>
        )}
      </div>

      <div className="space-y-2">
        <div className="flex items-center justify-between gap-4">
          <Label htmlFor="recipient">{t("send.sendTo")}</Label>
          <div className="flex items-center gap-3">
            <button
              type="button"
              onClick={pasteAddress}
              className="flex items-center gap-1 text-xs text-primary hover:underline"
            >
              <ClipboardPaste className="h-3 w-3" aria-hidden="true" />
              {t("common.paste")}
            </button>
            <Link
              href="/scan"
              className="flex items-center gap-1 text-xs text-primary hover:underline"
            >
              <QrCode className="h-3 w-3" aria-hidden="true" />
              {t("common.scan")}
            </Link>
          </div>
        </div>
        <Input
          id="recipient"
          value={recipient}
          onChange={(e) => setRecipient(e.target.value.trim())}
          placeholder="0x..."
          spellCheck={false}
          aria-invalid={!recipientValid}
          className="font-mono text-sm"
        />
        {!recipientValid && (
          <p className="text-sm text-destructive">{t("send.invalidAddress")}</p>
        )}
      </div>

      {feeData?.maxFeePerGas !== undefined && (
        <div className="space-y-1 text-sm">
          <p className="text-muted-foreground">
            Estimated network fee: {formatEther(feeWei)} {activeChain.nativeCurrency.symbol}
          </p>
          {feeIssue && (
            <p className="text-destructive">
              {feeIssue === "native-short"
                ? "Your ETH balance cannot cover this amount plus the network fee."
                : "You need ETH on this network to pay the network fee for a token transfer."}
            </p>
          )}
        </div>
      )}

      <Button
        onClick={handleSend}
        disabled={isBusy || !recipient || !amount || !recipientValid || !amountValid}
        className="glow-button h-12 w-full rounded-full text-base font-semibold"
      >
        {isBusy ? (
          <>
            <Loader className="mr-2 h-4 w-4" />
            {isConfirming ? t("send.confirming") : t("send.checkingWallet")}
          </>
        ) : (
          t("send.sendButton", { symbol: selectedSymbol })
        )}
      </Button>

      <p className="text-center text-xs text-muted-foreground">
        {t("send.sendsOn", { chain: activeChain.name })}
      </p>
      <SendStatusAnnouncement message={sendAnnouncement} />
    </div>
  )
}
