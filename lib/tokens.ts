import type { Address } from "viem";
import { base, baseSepolia } from "wagmi/chains";

export interface TrackedToken {
  symbol: string;
  name: string;
  address: Address;
  decimals: number;
  icon: string;
}

export const EURC_ENABLED = process.env.NEXT_PUBLIC_EURC_ENABLED === "true";

/** ERC20 tokens shown on the dashboard, per chain. */
const BASE_TOKENS_BY_CHAIN: Record<number, TrackedToken[]> = {
  [base.id]: [
    {
      symbol: "USDC",
      name: "USD Coin",
      address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
      decimals: 6,
      icon: "\u{1F4B5}",
    },
  ],
  [baseSepolia.id]: [
    {
      symbol: "USDC",
      name: "USD Coin",
      address: "0x036CbD53842c5426634e7929541eC2318f3dCF7e",
      decimals: 6,
      icon: "\u{1F4B5}",
    },
  ],
};

/** Optional EURC entries, gated by NEXT_PUBLIC_EURC_ENABLED until treasury is ready. */
const EURC_BY_CHAIN: Record<number, TrackedToken> = {
  [base.id]: {
    symbol: "EURC",
    name: "Euro Coin",
    address: "0x60a3E35Cc302bFA44Cb288Bc5a4F316Fdb1adb42",
    decimals: 6,
    icon: "\u{1F4B6}",
  },
  [baseSepolia.id]: {
    symbol: "EURC",
    name: "Euro Coin",
    address: "0x808456652fdb597867f38412077A9182bf77359F",
    decimals: 6,
    icon: "\u{1F4B6}",
  },
};

const CHAIN_ID =
  process.env.NEXT_PUBLIC_CHAIN_ENV === "mainnet" ? base.id : baseSepolia.id;

export const TRACKED_TOKENS: TrackedToken[] = [
  ...(BASE_TOKENS_BY_CHAIN[CHAIN_ID] ?? []),
  ...(EURC_ENABLED && EURC_BY_CHAIN[CHAIN_ID] ? [EURC_BY_CHAIN[CHAIN_ID]] : []),
];

export const ERC20_ABI = [
  {
    type: "function",
    name: "balanceOf",
    stateMutability: "view",
    inputs: [{ name: "account", type: "address" }],
    outputs: [{ type: "uint256" }],
  },
  {
    type: "function",
    name: "transfer",
    stateMutability: "nonpayable",
    inputs: [
      { name: "to", type: "address" },
      { name: "amount", type: "uint256" },
    ],
    outputs: [{ type: "bool" }],
  },
  {
    type: "function",
    name: "approve",
    stateMutability: "nonpayable",
    inputs: [
      { name: "spender", type: "address" },
      { name: "amount", type: "uint256" },
    ],
    outputs: [{ type: "bool" }],
  },
  {
    type: "function",
    name: "decimals",
    stateMutability: "view",
    inputs: [],
    outputs: [{ type: "uint8" }],
  },
  {
    type: "function",
    name: "symbol",
    stateMutability: "view",
    inputs: [],
    outputs: [{ type: "string" }],
  },
] as const;
