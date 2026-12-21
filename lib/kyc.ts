/**
 * KYC tier helpers for the web app.
 *
 * Pure functions only: no fetch, no React. Safe to unit-test with node:test.
 */

export type KycTier = 0 | 1 | 2 | 3

export type KycOutcome = "verified" | "failed" | "pending"

export type KycStatus = "unverified" | "pending" | "verified" | "rejected"

export interface KycTierInfo {
  tier: KycTier
  label: string
  dailyLimit: string
  description: string
}

/** Tier definitions matching the backend. */
export const KYC_TIERS: KycTierInfo[] = [
  { tier: 0, label: "Tier 0", dailyLimit: "500 USDC", description: "No verification (wallet only)." },
  { tier: 1, label: "Tier 1", dailyLimit: "1 000 USDC", description: "ID verified (BVN/NIN)." },
  { tier: 2, label: "Tier 2", dailyLimit: "1 500 USDC", description: "ID + address proof." },
  { tier: 3, label: "Tier 3", dailyLimit: "Unlimited", description: "Full verification." },
]

export const KYC_TIER_LABELS: Record<KycTier, string> = {
  0: "Tier 0 — No verification",
  1: "Tier 1 — ID verified",
  2: "Tier 2 — ID + address",
  3: "Tier 3 — Full verification",
}

export const KYC_TIER_LIMITS: Record<KycTier, string> = {
  0: "500 USDC",
  1: "1 000 USDC",
  2: "1 500 USDC",
  3: "Unlimited",
}

/** Features and the minimum tier they need. */
export const KYC_FEATURE_TIERS: Record<string, KycTier> = {
  "Connect wallet": 0,
  "Receive crypto": 0,
  "Send crypto": 0,
  "Buy with Naira": 1,
  "Sell for Naira": 1,
  "Withdraw to bank": 1,
  "Withdraw to external wallet": 2,
  "High-value transfers": 2,
  "Merchant settlements": 3,
}

export function tierLabel(tier: number): string {
  const t = (tier >= 0 && tier <= 3 ? tier : 0) as KycTier
  return KYC_TIER_LABELS[t]
}

export function tierLimit(tier: number): string {
  const t = (tier >= 0 && tier <= 3 ? tier : 0) as KycTier
  return KYC_TIER_LIMITS[t]
}

export function tierInfo(tier: number): KycTierInfo {
  const t = (tier >= 0 && tier <= 3 ? tier : 0) as KycTier
  return KYC_TIERS[t]
}

export function featuresForTier(tier: number): string[] {
  const t = tier < 0 ? 0 : tier > 3 ? 3 : tier
  return Object.entries(KYC_FEATURE_TIERS)
    .filter(([, min]) => min <= t)
    .map(([name]) => name)
}

export function featuresRequiringTier(tier: number): string[] {
  return Object.entries(KYC_FEATURE_TIERS)
    .filter(([, min]) => min === tier)
    .map(([name]) => name)
}

export function minTierForFeature(feature: string): KycTier {
  return KYC_FEATURE_TIERS[feature] ?? 0
}

export function isVerifiedTier(tier: number): boolean {
  return tier >= 1
}

export function kycStatusLabel(statusOrOutcome: string): string {
  const value = statusOrOutcome.toLowerCase()
  if (value === "verified" || value === "approved") return "Verified"
  if (value === "pending") return "Pending"
  if (value === "failed" || value === "rejected") return "Rejected"
  if (value === "unverified") return "Not verified"
  return statusOrOutcome
}

export function describeKycOutcome(outcome: string): { title: string; description: string } {
  const value = outcome.toLowerCase()
  if (value === "verified") {
    return { title: "Verification approved", description: "Your identity is verified. Your tier has been updated." }
  }
  if (value === "pending") {
    return { title: "Verification pending", description: "Your verification is still being processed. Check back later." }
  }
  if (value === "failed" || value === "rejected") {
    return { title: "Verification rejected", description: "Your verification was not approved. You can try again." }
  }
  return { title: "Verification", description: "Start verification to raise your tier." }
}

export function describeKycStatus(status: string): { title: string; description: string } {
  return describeKycOutcome(status)
}

// Aliases for compatibility with various naming conventions.
export const getTierLabel = tierLabel
export const getTierLimit = tierLimit
export const getTierInfo = tierInfo
export const featuresByTier = featuresForTier
export const kycStatusTitle = kycStatusLabel
