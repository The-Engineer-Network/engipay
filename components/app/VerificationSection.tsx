"use client"

import { useEffect } from "react"
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card"
import { Button } from "@/components/ui/button"
import { useToast } from "@/hooks/use-toast"
import {
  ApiRequestError,
  getKycSession,
  getMe,
  startKycSession,
  type KycSessionResponse,
} from "@/lib/api-client"
import { kycStatusLabel, tierLabel, tierLimit, featuresForTier, describeKycOutcome, KYC_FEATURE_TIERS } from "@/lib/kyc"

export function VerificationSection() {
  const { toast } = useToast()
  const queryClient = useQueryClient()

  const me = useQuery({
    queryKey: ["me"],
    queryFn: getMe,
    retry: false,
  })

  const session = useQuery({
    queryKey: ["kyc-session"],
    queryFn: getKycSession,
    retry: false,
  })

  // Refresh after the user returns from the provider's flow.
  useEffect(() => {
    const onFocus = () => {
      void queryClient.invalidateQueries({ queryKey: ["kyc-session"] })
      void queryClient.invalidateQueries({ queryKey: ["me"] })
    }
    window.addEventListener("focus", onFocus)
    return () => window.removeEventListener("focus", onFocus)
  }, [queryClient])

  const start = useMutation({
    mutationFn: startKycSession,
    onSuccess: (result: KycSessionResponse) => {
      toast({ title: "Verification started" })
      if (result.redirect_url) {
        window.location.assign(result.redirect_url)
      }
    },
    onError: (error) => {
      toast({
        title: "Could not start verification",
        description: error instanceof ApiRequestError ? error.message : "Try again.",
        variant: "destructive",
      })
    },
  })

  const tier = me.data?.tier ?? 0
  const latest = session.data
  const status = latest
    ? latest.outcome === "verified"
      ? "verified"
      : latest.outcome === "pending"
        ? "pending"
        : "rejected"
    : "unverified"
  const outcomeInfo = latest ? describeKycOutcome(latest.outcome) : describeKycOutcome("")

  return (
    <Card>
      <CardHeader>
        <CardTitle className="text-base">Verification</CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        <div className="flex items-center justify-between gap-4">
          <span className="text-sm text-muted-foreground">Current tier</span>
          <span className="text-sm font-medium">{tierLabel(tier)}</span>
        </div>
        <div className="flex items-center justify-between gap-4">
          <span className="text-sm text-muted-foreground">Daily limit</span>
          <span className="text-sm font-medium">{me.data?.daily_limit ?? tierLimit(tier)}</span>
        </div>
        <div className="flex items-center justify-between gap-4">
          <span className="text-sm text-muted-foreground">Status</span>
          <span className="text-sm font-medium">{kycStatusLabel(status)}</span>
        </div>

        {latest && (
          <p className="text-sm text-muted-foreground">{outcomeInfo.description}</p>
        )}

        {status !== "verified" && (
          <Button
            className="w-full"
            onClick={() => start.mutate()}
            disabled={start.isPending || me.isLoading}
          >
            {start.isPending ? "Starting…" : "Start verification"}
          </Button>
        )}

        <div className="space-y-2">
          <p className="text-sm font-medium">Features by tier</p>
          <ul className="space-y-1 text-sm text-muted-foreground">
            {Object.entries(
              Object.entries(KYC_FEATURE_TIERS).reduce<Record<number, string[]>>((acc, [feature, min]) => {
                acc[min] = acc[min] ?? []
                acc[min].push(feature)
                return acc
              }, {})
            ).map(([t, features]) => (
              <li key={t}>
                <span className="font-medium text-foreground">Tier {t}:</span>{" "}
                {features.join(", ")}
              </li>
            ))}
          </ul>
        </div>
      </CardContent>
    </Card>
  )
}

export default VerificationSection
