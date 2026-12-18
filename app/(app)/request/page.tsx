"use client"

import { PageHeader } from "@/components/app/PageHeader"
import { MyPaymentRequests } from "@/components/payments/MyPaymentRequests"

export default function RequestPage() {
  return (
    <div className="mx-auto max-w-3xl">
      <PageHeader
        title="Payment requests"
        description="See what you took per day and per asset, and export it for your books."
      />
      <MyPaymentRequests />
    </div>
  )
}
