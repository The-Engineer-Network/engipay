# Web app contributor guide

This guide covers the folder structure of the Next.js app, the rule that all API calls go through one shared client, how to add a new endpoint end to end, how to handle merge conflicts in shared files, and how to write hook and end-to-end tests.

---

## Folder structure

```
engipay/
├── app/                   # Next.js App Router pages
│   ├── (app)/             # Authenticated shell (dashboard, send, buy, …)
│   └── (marketing)/       # Public pages (features, about, help, …)
├── components/
│   ├── ui/                # Primitive UI components (button, card, input, …)
│   ├── dashboard/         # Dashboard-specific compound components
│   ├── payments/          # Payment flow components
│   └── …                  # Other feature-area component groups
├── contexts/              # React contexts (wallet, Stellar wallet)
├── docs/                  # Developer guides (you are here)
├── e2e/                   # Playwright browser smoke tests
├── hooks/                 # React custom hooks (use-engipay-balances, …)
├── lib/                   # Pure logic, the API client, utilities, tests
│   ├── api.ts             # ← THE ONLY place raw fetch calls are made
│   ├── amountValidation.ts
│   ├── buy.ts
│   ├── stellar.ts
│   └── …
├── public/                # Static assets
└── types/                 # Shared TypeScript types
```

The `lib/` directory is the boundary between React and pure business logic. Code in `lib/` has no React imports; it is tested with the Node.js built-in test runner. Code that needs React state or lifecycle belongs in `hooks/` or `components/`.

---

## The API client rule

**All HTTP calls to the EngiPay backend go through `lib/api.ts`.** No component, hook, or page may call `fetch` directly with an `Authorization` header or construct an `API_BASE_URL` URL.

The two entry points in `lib/api.ts` are:

| Function | When to use |
|---|---|
| `apiRequest<T>(path, init?)` | Endpoints that require a signed-in session. Reads the JWT from `localStorage` and throws `ApiRequestError(401)` if none is stored. |
| `apiPublicRequest<T>(path, init?)` | Endpoints that need no session, such as sign-in steps. |

Both functions:

- Prepend `NEXT_PUBLIC_API_URL` to the path, so the base URL is never duplicated in calling code.
- Set `Content-Type: application/json` automatically when a body is present.
- Parse the API's standard `{ error: { code, message } }` envelope and throw a typed `ApiRequestError` on non-2xx responses.
- Return `undefined` for 204 No Content.
- Clear the stored session token automatically on 401, so the UI returns to the sign-in screen.

**Why this matters.** The API client was emptied twice by merges that kept only one side of a conflict. Because all callers import from one file, that one file is the only place to watch.

---

## Adding a new endpoint end to end

The example below adds `GET /v1/profile` which returns `{ username: string; email: string }`.

### 1. Add the response type and the calling function to `lib/api.ts`

```ts
// lib/api.ts  (add after the existing exports)

/** Returned by GET /v1/profile. */
export interface UserProfile {
  username: string
  email: string
}

/** Fetches the authenticated user's profile. */
export async function fetchProfile(): Promise<UserProfile> {
  const result = await apiRequest<UserProfile>("/v1/profile")
  if (!result) throw new ApiRequestError(502, "empty_response", "Profile response was empty.")
  return result
}
```

Putting the type and function in `lib/api.ts` keeps the response shape in one place. If the API changes the shape, there is exactly one file to update.

### 2. Write a unit test in `lib/api.test.ts`

The test runner is Node's built-in `--experimental-strip-types` runner; no Jest, no Vitest.

```ts
// lib/api.test.ts  (add a new describe block)

import { describe, it, mock } from "node:test"
import assert from "node:assert/strict"
import { ApiRequestError } from "./api.ts"

describe("fetchProfile", () => {
  it("throws ApiRequestError when there is no session", async () => {
    // The test environment has no window, so readSessionToken returns null.
    const { fetchProfile } = await import("./api.ts")

    await assert.rejects(fetchProfile(), (err: unknown) => {
      assert.ok(err instanceof ApiRequestError)
      assert.equal(err.status, 401)
      assert.equal(err.code, "unauthorized")
      return true
    })
  })
})
```

Run the suite to make sure nothing is broken before continuing:

```bash
npm test
```

### 3. Write a React hook in `hooks/`

Hooks own the React lifecycle (loading state, error state, re-fetch). They call the function from `lib/api.ts`, not `fetch` directly.

```ts
// hooks/use-profile.ts
"use client"

import { useEffect, useState } from "react"
import { fetchProfile, type UserProfile } from "../lib/api.ts"

interface UseProfileResult {
  profile: UserProfile | null
  isLoading: boolean
  error: string | null
}

export function useProfile(): UseProfileResult {
  const [profile, setProfile] = useState<UserProfile | null>(null)
  const [isLoading, setIsLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    setIsLoading(true)

    fetchProfile()
      .then((data) => {
        if (!cancelled) { setProfile(data); setIsLoading(false) }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Failed to load profile")
          setIsLoading(false)
        }
      })

    return () => { cancelled = true }
  }, [])

  return { profile, isLoading, error }
}
```

### 4. Use the hook in a component or page

```tsx
// app/(app)/settings/page.tsx  (abbreviated)
import { useProfile } from "../../../hooks/use-profile.ts"

export default function SettingsPage() {
  const { profile, isLoading, error } = useProfile()

  if (isLoading) return <p>Loading…</p>
  if (error)     return <p>Error: {error}</p>
  if (!profile)  return null

  return <p>Signed in as {profile.username}</p>
}
```

---

## Resolving merge conflicts in shared files

`lib/api.ts` is imported by many features, so it sees frequent conflicts. The rule is simple: **never discard an export when resolving a conflict**. Both sides must end up in the file.

### Step-by-step

1. Open the conflicting file and find every `<<<<<<< / ======= / >>>>>>>` block.
2. For each block, keep everything from both sides unless the two sides are genuinely mutually exclusive (a rename, not an addition).
3. If a function appears on both sides with different bodies, decide which body is correct and keep one — but keep the function itself.
4. Run `npm run typecheck` after resolving. A missing export shows up as a type error at the import site, not silently at runtime.
5. Run `npm test` to confirm existing behaviour is intact.

### Example

```
<<<<<<< HEAD
export async function fetchProfile(): Promise<UserProfile> { … }
=======
export async function fetchQuote(asset: string): Promise<BuyQuote> { … }
>>>>>>> feature/buy-quote
```

The correct resolution keeps both:

```ts
export async function fetchProfile(): Promise<UserProfile> { … }
export async function fetchQuote(asset: string): Promise<BuyQuote> { … }
```

Do not resolve by picking one side. That is what emptied the file twice.

---

## Writing hook tests

Hooks in `hooks/` are React-specific and cannot run directly under the Node test runner. Test the **logic they depend on** at the `lib/` layer instead, and cover the React behaviour with Playwright if the interaction is user-visible (see below).

For example, `use-engipay-balances.ts` calls `fetch` directly. If you refactor it to call `apiRequest`, the `lib/api.test.ts` file covers the auth and error-handling paths. Write tests for any pure helper the hook calls:

```ts
// lib/api.test.ts
describe("readSessionToken", () => {
  it("returns null in environments without window", () => {
    const { readSessionToken } = await import("./api.ts")
    assert.equal(readSessionToken(), null)
  })
})
```

---

## Writing end-to-end tests

E2E tests live in `e2e/` and use Playwright. They run against the production build:

```bash
npm run build
npx playwright install chromium
npm run test:e2e
```

They cover user-visible behaviour that typecheck and unit tests cannot catch: broken layouts, hydration errors, missing route handlers. Keep them focused and fast.

```ts
// e2e/profile.spec.ts  (example)
import { expect, test } from "@playwright/test"

test("settings page shows username for a signed-in user", async ({ page }) => {
  // Seed localStorage with a test token before the page loads.
  await page.addInitScript(() => {
    localStorage.setItem("engipay-token", "test-token-for-e2e")
  })

  await page.goto("/settings")
  await expect(page.getByText("Signed in as")).toBeVisible()
})
```

**What belongs in E2E tests:**
- Pages render without throwing (the existing smoke suite already covers public pages).
- Authenticated pages show the right gate (sign-in prompt) for signed-out visitors.
- Critical user flows complete without a console error (send, buy, receive).

**What does not belong in E2E tests:**
- Business logic (amount validation, address parsing). Those go in `lib/*.test.ts`.
- API response shapes. Those go in `lib/api.test.ts`.

---

## CI checks

Before opening a pull request, run the same checks CI runs:

```bash
npm run typecheck   # catches missing exports and type errors
npm test            # runs lib/**/*.test.ts
npm run build       # catches import errors that typecheck misses
```

See [DEVELOPMENT.md](../DEVELOPMENT.md) for the full checklist including E2E and backend checks.
