export interface ReadContractsOptions {
  contracts: unknown[]
  query: { enabled: boolean }
}

export interface ReadContractsResult {
  data?: Array<{ status: string; result?: unknown }>
  isLoading: boolean
  refetch: () => Promise<unknown>
}

export const activeChain = { rpcUrls: { default: { http: ["http://test.local"] } } }

let readContractsOptions: ReadContractsOptions | undefined
let readContractsResult: ReadContractsResult = {
  data: undefined,
  isLoading: false,
  refetch: async () => undefined,
}
let signMessageAsync: (input: { message: string }) => Promise<string> =
  async () => {
    throw new Error("signMessageAsync was not configured for this test")
  }

export function configureReadContracts(result: ReadContractsResult): void {
  readContractsResult = result
  readContractsOptions = undefined
}

export function getReadContractsOptions(): ReadContractsOptions | undefined {
  return readContractsOptions
}

export function useReadContracts(
  options: ReadContractsOptions
): ReadContractsResult {
  readContractsOptions = options
  return readContractsResult
}

export function configureSignMessageAsync(
  implementation: (input: { message: string }) => Promise<string>
): void {
  signMessageAsync = implementation
}

export function useSignMessage() {
  return { signMessageAsync }
}
