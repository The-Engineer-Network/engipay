"use client"

import { PageHeader } from "@/components/app/PageHeader"
import { PendingServiceNote } from "@/components/app/PendingServiceNote"
import { Card, CardContent } from "@/components/ui/card"
import { Receipt } from "lucide-react"
import { useTranslations } from "@/components/I18nProvider"

export default function ActivityPage() {
  const t = useTranslations()
  return (
    <div className="mx-auto max-w-2xl">
      <PageHeader
        title={t("activity.title")}
        description={t("activity.description")}
      />

      <Card>
        <CardContent className="flex flex-col items-center gap-3 p-12 text-center">
          <span className="flex h-12 w-12 items-center justify-center rounded-full bg-muted text-muted-foreground">
            <Receipt className="h-5 w-5" aria-hidden="true" />
          </span>
          <h2 className="font-medium">{t("activity.noActivity")}</h2>
          <p className="max-w-sm text-sm text-muted-foreground">
            {t("activity.noActivityDesc")}
          </p>
        </CardContent>
      </Card>

      <div className="mt-6">
        <PendingServiceNote>
          {t("activity.pendingNote")}
        </PendingServiceNote>
      </div>
    </div>
  )
}
