/**
 * Test-only module resolver for the EngiPay hook tests.
 *
 * Redirects `react`, wagmi and API client imports to test doubles that reuse
 * the real API transport where appropriate. This lets the hook tests run
 * under `node --test` with a stubbed global fetch, without changing production
 * code.
 */
import { existsSync } from "node:fs"
import path from "node:path"
import { pathToFileURL } from "node:url"

const root = path.resolve(import.meta.dirname, "..")

function localModule(relativePath) {
  return {
    url: pathToFileURL(path.join(root, relativePath)).href,
    shortCircuit: true,
  }
}

export function resolve(specifier, context, nextResolve) {
  if (specifier === "react") return localModule("lib/test-hook-react.ts")
  if (specifier === "wagmi") return localModule("lib/test-hook-wagmi.ts")
  if (specifier === "wagmi/chains") {
    return localModule("lib/test-hook-wagmi-chains.ts")
  }
  if (specifier === "@/lib/wagmi.ts") return localModule("lib/test-hook-wagmi.ts")
  if (
    specifier === "./wagmi.ts" &&
    context.parentURL === pathToFileURL(path.join(root, "lib/pos.ts")).href
  ) {
    return localModule("lib/test-hook-wagmi.ts")
  }
  if (
    specifier === "@/lib/api-client" ||
    specifier === "@/lib/api-client.ts"
  ) {
    return localModule("lib/test-engipay-api-client.ts")
  }

  if (!specifier.startsWith("@/")) return nextResolve(specifier, context)

  const base = path.join(root, specifier.slice(2))
  for (const candidate of [base, `${base}.ts`, `${base}.tsx`, `${base}.js`]) {
    if (existsSync(candidate) && !candidate.endsWith(path.sep)) {
      return { url: pathToFileURL(candidate).href, shortCircuit: true }
    }
  }
  return nextResolve(specifier, context)
}
