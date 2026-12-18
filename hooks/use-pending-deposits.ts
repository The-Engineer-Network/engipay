"use client"

import { useCallback, useEffect, useState } from "react"
import type { PendingDeposit } from "@/lib/pending-deposits-types"

export type { PendingDeposit }

interface UsePendingDepositsResult {
  deposits: PendingDeposit[]
  isLoading: boolean
  error: string | null
  refetch: () => void
}

/**
 * Polls GET /v1/deposits/pending every `pollMs` milliseconds (default 15 s).
 *
 * Requires an authenticated session JWT in localStorage under "engipay-token".
 * When no token is present the hook returns an empty list immediately.
 *
 * The list empties once all pending deposits have been credited and removed
 * by the chain watcher.
 */
export function usePendingDeposits(pollMs = 15_000): UsePendingDepositsResult {
  const [deposits, setDeposits] = useState<PendingDeposit[]>([])
  const [isLoading, setIsLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [tick, setTick] = useState(0)

  const refetch = useCallback(() => setTick((n) => n + 1), [])

  useEffect(() => {
    let cancelled = false

    const token =
      typeof window !== "undefined" ? localStorage.getItem("engipay-token") : null
    if (!token) return

    setIsLoading(true)
    setError(null)

    fetch("/api/v1/deposits/pending", {
      headers: { Authorization: `Bearer ${token}` },
    })
      .then(async (res) => {
        if (!res.ok) throw new Error(`HTTP ${res.status}`)
        return res.json() as Promise<PendingDeposit[]>
      })
      .then((data) => {
        if (!cancelled) {
          setDeposits(Array.isArray(data) ? data : [])
          setIsLoading(false)
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Failed to load pending deposits")
          setIsLoading(false)
        }
      })

    return () => {
      cancelled = true
    }
  }, [tick])

  // Poll on interval so the confirmation count updates without manual refresh.
  useEffect(() => {
    if (pollMs <= 0) return
    const id = setInterval(() => setTick((n) => n + 1), pollMs)
    return () => clearInterval(id)
  }, [pollMs])

  return { deposits, isLoading, error, refetch }
}
