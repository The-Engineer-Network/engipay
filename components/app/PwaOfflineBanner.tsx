"use client";

import { useEffect, useState } from "react";

interface BeforeInstallPromptEvent extends Event {
  prompt(): Promise<void>;
}

export function PwaOfflineBanner() {
  const [offline, setOffline] = useState(false);
  const [installPrompt, setInstallPrompt] = useState<BeforeInstallPromptEvent | null>(null);

  useEffect(() => {
    setOffline(!navigator.onLine);
    const onOffline = () => setOffline(true);
    const onOnline = () => setOffline(false);
    const onBeforeInstall = (e: Event) => {
      e.preventDefault();
      setInstallPrompt(e as BeforeInstallPromptEvent);
    };

    window.addEventListener("offline", onOffline);
    window.addEventListener("online", onOnline);
    window.addEventListener("beforeinstallprompt", onBeforeInstall);

    if ("serviceWorker" in navigator) {
      navigator.serviceWorker.register("/sw.js").catch(() => undefined);
    }

    return () => {
      window.removeEventListener("offline", onOffline);
      window.removeEventListener("online", onOnline);
      window.removeEventListener("beforeinstallprompt", onBeforeInstall);
    };
  }, []);

  if (!offline && !installPrompt) return null;

  return (
    <div className="border-b px-4 py-2 text-xs flex items-center justify-between gap-3">
      {offline ? (
        <span role="status">You are offline. Cached pages are available, but live balances require a connection.</span>
      ) : (
        <span>Install EngiPay for faster access and offline support.</span>
      )}
      {installPrompt && (
        <button
          type="button"
          onClick={() => {
            void installPrompt.prompt();
            setInstallPrompt(null);
          }}
          className="rounded border px-2.5 py-1 font-medium"
        >
          Install app
        </button>
      )}
    </div>
  );
}
