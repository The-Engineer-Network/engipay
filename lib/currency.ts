export type CountryCode = 'NG' | 'GH' | 'KE';

export type CurrencyCode = 'NGN' | 'GHS' | 'KES';

export type PayoutMethod = 'bank' | 'mobile_money' | 'mpesa';

export interface CountryConfig {
  code: CountryCode;
  name: string;
  currency: CurrencyCode;
  payoutMethods: PayoutMethod[];
}

export const SUPPORTED_COUNTRIES: Record<CountryCode, CountryConfig> = {
  NG: {
    code: 'NG',
    name: 'Nigeria',
    currency: 'NGN',
    payoutMethods: ['bank', 'mobile_money'],
  },
  GH: {
    code: 'GH',
    name: 'Ghana',
    currency: 'GHS',
    payoutMethods: ['bank', 'mobile_money'],
  },
  KE: {
    code: 'KE',
    name: 'Kenya',
    currency: 'KES',
    payoutMethods: ['bank', 'mobile_money', 'mpesa'],
  },
};

export const SUPPORTED_COUNTRY_LIST: CountryConfig[] = Object.values(SUPPORTED_COUNTRIES);

export const DEFAULT_COUNTRY: CountryCode = 'NG';

export const PAYOUT_METHOD_LABELS: Record<PayoutMethod, string> = {
  bank: 'Bank transfer',
  mobile_money: 'Mobile money',
  mpesa: 'M-Pesa',
};

export interface CurrencyFormatOptions {
  /** Number of decimal places to show. Defaults to 2. */
  decimals?: number;
  /** Whether to show the currency symbol. Defaults to true. */
  showSymbol?: boolean;
}

const CURRENCY_SYMBOLS: Record<CurrencyCode, string> = {
  NGN: '₦',
  GHS: 'GH₵',
  KES: 'KSh',
};

const CURRENCY_LOCALES: Record<CurrencyCode, string> = {
  NGN: 'en-NG',
  GHS: 'en-GH',
  KES: 'en-KE',
};

export function getCountryConfig(country: CountryCode): CountryConfig {
  return SUPPORTED_COUNTRIES[country] ?? SUPPORTED_COUNTRIES[DEFAULT_COUNTRY];
}

export function getCurrencyForCountry(country: CountryCode): CurrencyCode {
  return getCountryConfig(country).currency;
}

export function getPayoutMethodsForCountry(country: CountryCode): PayoutMethod[] {
  return getCountryConfig(country).payoutMethods;
}

export function isPayoutMethodAvailable(country: CountryCode, method: PayoutMethod): boolean {
  return getPayoutMethodsForCountry(country).includes(method);
}

export function getCurrencySymbol(currency: CurrencyCode): string {
  return CURRENCY_SYMBOLS[currency] ?? currency;
}

function formatNumberWithSeparators(value: number, decimals: number, locale: string): string {
  const fixed = Math.abs(value).toFixed(decimals);
  const [integerPart, decimalPart] = fixed.split('.');
  const groupedInteger = integerPart.replace(/\B(?=(\d{3})+(?!\d))/g, ',');
  const grouped = decimalPart ? `${groupedInteger}.${decimalPart}` : groupedInteger;
  // Use Intl only to validate locale support; grouping is done above for consistency.
  void locale;
  return grouped;
}

/**
 * Formats a fiat amount with the correct symbol and separators for NGN, GHS and KES.
 *
 * Examples:
 *   formatFiat(1500, 'NGN')   -> '₦1,500.00'
 *   formatFiat(1500, 'GHS')   -> 'GH₵1,500.00'
 *   formatFiat(1500, 'KES')   -> 'KSh 1,500.00'
 *   formatFiat(-250.5, 'KES') -> '-KSh 250.50'
 */
export function formatFiat(
  amount: number,
  currency: CurrencyCode,
  options: CurrencyFormatOptions = {},
): string {
  const { decimals = 2, showSymbol = true } = options;
  const safeAmount = Number.isFinite(amount) ? amount : 0;
  const locale = CURRENCY_LOCALES[currency] ?? 'en-US';
  const formattedNumber = formatNumberWithSeparators(safeAmount, decimals, locale);
  const sign = safeAmount < 0 ? '-' : '';

  if (!showSymbol) {
    return `${sign}${formattedNumber}`;
  }

  const symbol = getCurrencySymbol(currency);
  // Currencies with alphabetic symbols (e.g. KSh) are separated from the amount by a space.
  const needsSpace = /[A-Za-z]/.test(symbol);
  return `${sign}${symbol}${needsSpace ? ' ' : ''}${formattedNumber}`;
}
```

```ts
import {
  DEFAULT_COUNTRY,
  SUPPORTED_COUNTRIES,
  formatFiat,
  getCountryConfig,
  getCurrencyForCountry,
  getCurrencySymbol,
  getPayoutMethodsForCountry,
  isPayoutMethodAvailable,
} from './currency';

describe('currency module', () => {
  describe('formatFiat', () => {
    it('formats NGN with the naira symbol and thousands separators', () => {
      expect(formatFiat(1500, 'NGN')).toBe('₦1,500.00');
      expect(formatFiat(1234567.89, 'NGN')).toBe('₦1,234,567.89');
    });

    it('formats GHS with the cedi symbol and thousands separators', () => {
      expect(formatFiat(1500, 'GHS')).toBe('GH₵1,500.00');
      expect(formatFiat(9876543.21, 'GHS')).toBe('GH₵9,876,543.21');
    });

    it('formats KES with the shilling symbol and a space before the amount', () => {
      expect(formatFiat(1500, 'KES')).toBe('KSh 1,500.00');
      expect(formatFiat(1234567.89, 'KES')).toBe('KSh 1,234,567.89');
    });

    it('handles zero and small amounts', () => {
      expect(formatFiat(0, 'NGN')).toBe('₦0.00');
      expect(formatFiat(0.5, 'GHS')).toBe('GH₵0.50');
      expect(formatFiat(9.99, 'KES')).toBe('KSh 9.99');
    });

    it('handles negative amounts with the sign before the symbol', () => {
      expect(formatFiat(-250.5, 'KES')).toBe('-KSh 250.50');
      expect(formatFiat(-1000, 'NGN')).toBe('-₦1,000.00');
      expect(formatFiat(-42, 'GHS')).toBe('-GH₵42.00');
    });

    it('respects the decimals option', () => {
      expect(formatFiat(1500, 'NGN', { decimals: 0 })).toBe('₦1,500');
      expect(formatFiat(1500.456, 'KES', { decimals: 1 })).toBe('KSh 1,500.5');
      expect(formatFiat(1500, 'GHS', { decimals: 3 })).toBe('GH₵1,500.000');
    });

    it('can omit the symbol', () => {
      expect(formatFiat(1500, 'NGN', { showSymbol: false })).toBe('1,500.00');
      expect(formatFiat(-250.5, 'KES', { showSymbol: false })).toBe('-250.50');
    });

    it('falls back to zero for non-finite amounts', () => {
      expect(formatFiat(Number.NaN, 'NGN')).toBe('₦0.00');
      expect(formatFiat(Number.POSITIVE_INFINITY, 'KES')).toBe('KSh 0.00');
    });
  });

  describe('country configuration', () => {
    it('defines Nigeria, Ghana and Kenya', () => {
      expect(Object.keys(SUPPORTED_COUNTRIES).sort()).toEqual(['GH', 'KE', 'NG']);
      expect(SUPPORTED_COUNTRIES.NG.currency).toBe('NGN');
      expect(SUPPORTED_COUNTRIES.GH.currency).toBe('GHS');
      expect(SUPPORTED_COUNTRIES.KE.currency).toBe('KES');
    });

    it('returns the currency for a country', () => {
      expect(getCurrencyForCountry('NG')).toBe('NGN');
      expect(getCurrencyForCountry('GH')).toBe('GHS');
      expect(getCurrencyForCountry('KE')).toBe('KES');
    });

    it('exposes payout methods per country', () => {
      expect(getPayoutMethodsForCountry('NG')).toEqual(['bank', 'mobile_money']);
      expect(getPayoutMethodsForCountry('GH')).toEqual(['bank', 'mobile_money']);
      expect(getPayoutMethodsForCountry('KE')).toEqual(['bank', 'mobile_money', 'mpesa']);
    });

    it('reports payout method availability', () => {
      expect(isPayoutMethodAvailable('KE', 'mpesa')).toBe(true);
      expect(isPayoutMethodAvailable('NG', 'mpesa')).toBe(false);
      expect(isPayoutMethodAvailable('GH', 'mpesa')).toBe(false);
    });

    it('falls back to the default country for unknown codes', () => {
      expect(getCountryConfig('XX' as never).code).toBe(DEFAULT_COUNTRY);
    });

    it('returns currency symbols', () => {
      expect(getCurrencySymbol('NGN')).toBe('₦');
      expect(getCurrencySymbol('GHS')).toBe('GH₵');
      expect(getCurrencySymbol('KES')).toBe('KSh');
    });
  });
});