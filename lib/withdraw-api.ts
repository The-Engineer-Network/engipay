import { apiPublicRequest, apiRequest } from "@/lib/api";

export interface WithdrawalAsset {
  symbol: string;
  name: string;
  decimals: number;
  networks: Array<{ chain: string; decimals: number }>;
}

export interface WithdrawalBalance {
  asset: string;
  available_minor: number;
  available: string;
  held_minor: number;
  held: string;
}

export interface WithdrawalRequest {
  amount: number;
  estimated_network_fee: number;
  destination: string;
  asset: string;
  chain: string;
}

export interface WithdrawalResponse {
  id: string;
  user_id: string;
  amount: number;
  estimated_network_fee: number;
  status: string;
  receipt?: unknown;
}

/** Public network metadata from the same source of truth as the API. */
export async function getWithdrawalAssets(): Promise<WithdrawalAsset[]> {
  const result = await apiPublicRequest<WithdrawalAsset[]>("/v1/assets");
  if (!result) throw new Error("The API did not return supported assets.");
  return result;
}

/** The authenticated balances endpoint returns a plain array, not { balances }. */
export async function getWithdrawalBalances(): Promise<WithdrawalBalance[]> {
  const result = await apiRequest<WithdrawalBalance[]>("/v1/balances");
  return result ?? [];
}

/** POST /v1/withdrawals — the user identity comes from the authenticated session. */
export async function createWithdrawal(
  request: WithdrawalRequest,
  idempotencyKey: string
): Promise<WithdrawalResponse> {
  const result = await apiRequest<WithdrawalResponse>("/v1/withdrawals", {
    method: "POST",
    headers: { "Idempotency-Key": idempotencyKey },
    body: JSON.stringify(request),
  });
  if (!result) throw new Error("API did not return a withdrawal response.");
  return result;
}
