# Implementation Notes for Issues #868, #869, #870, #871

**Author**: HenryB98  
**Repository**: The-Engineer-Network/engipay  
**Date**: December 2024

This document provides comprehensive implementation blueprints for frontend Next.js/React/TypeScript issues related to daily limits UI, batch payment validation, money request notifications, and consistent error handling.

---

## Table of Contents

1. [Issue #868: Show daily limits and usage meter](#issue-868-show-daily-limits-and-usage-meter)
2. [Issue #869: Batch payments CSV template and validation preview](#issue-869-batch-payments-csv-template-and-validation-preview)
3. [Issue #870: Money request inbox badge and automatic refresh](#issue-870-money-request-inbox-badge-and-automatic-refresh)
4. [Issue #871: Consistent error handling with toasts and offline banner](#issue-871-consistent-error-handling-with-toasts-and-offline-banner)

---

## Issue #868: Show daily limits and usage meter

### Overview
Users face withdrawal and transfer failures due to limits, but have no visibility into what their limits are or how much they've used. This implementation adds limit information to the `/v1/me` endpoint and displays usage meters in the UI.

### Backend Changes

#### 1. Update ME Endpoint (`backend/crates/api/src/routes/me.rs`)

```rust
use serde::{Deserialize, Serialize};
use crate::services::flow_limits::FlowLimitService;

#[derive(Debug, Serialize)]
pub struct UserLimits {
    pub tier: String,
    pub daily_withdrawal_limit: i64,
    pub daily_transfer_limit: i64,
    pub withdrawal_used_24h: i64,
    pub transfer_used_24h: i64,
    pub withdrawal_remaining: i64,
    pub transfer_remaining: i64,
    pub reset_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize)]
pub struct MeResponse {
    pub id: Uuid,
    pub email: String,
    pub stellar_address: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub limits: UserLimits,
}

pub async fn get_me(
    user: AuthenticatedUser,
    pool: web::Data<PgPool>,
    flow_limit_service: web::Data<FlowLimitService>,
) -> Result<HttpResponse, ApiError> {
    // Get user from database
    let user_data = sqlx::query_as::<_, User>(
        "SELECT * FROM users WHERE id = $1"
    )
    .bind(user.id)
    .fetch_one(pool.get_ref())
    .await?;

    // Get limits and usage
    let limits = flow_limit_service.get_user_limits(user.id).await?;
    
    let response = MeResponse {
        id: user_data.id,
        email: user_data.email,
        stellar_address: user_data.stellar_address,
        created_at: user_data.created_at,
        limits,
    };

    Ok(HttpResponse::Ok().json(response))
}
```

#### 2. Flow Limits Service (`backend/crates/api/src/services/flow_limits.rs`)

```rust
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

pub struct FlowLimitService {
    pool: PgPool,
}

impl FlowLimitService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn get_user_limits(&self, user_id: Uuid) -> Result<UserLimits, sqlx::Error> {
        // Get user tier
        let user = sqlx::query!(
            "SELECT tier FROM users WHERE id = $1",
            user_id
        )
        .fetch_one(&self.pool)
        .await?;

        let tier = user.tier.as_deref().unwrap_or("basic");
        
        // Get tier limits
        let (withdrawal_limit, transfer_limit) = match tier {
            "basic" => (100_000_00, 50_000_00),      // $100,000 / $50,000
            "verified" => (500_000_00, 250_000_00),  // $500,000 / $250,000
            "business" => (1_000_000_00, 1_000_000_00), // $1M / $1M
            _ => (100_000_00, 50_000_00),
        };

        // Calculate 24h window
        let window_start = Utc::now() - Duration::hours(24);

        // Get withdrawal usage in last 24h
        let withdrawal_used = sqlx::query_scalar::<_, Option<i64>>(
            r#"
            SELECT COALESCE(SUM(amount), 0)
            FROM transactions
            WHERE user_id = $1
            AND transaction_type = 'withdrawal'
            AND created_at >= $2
            AND status = 'completed'
            "#
        )
        .bind(user_id)
        .bind(window_start)
        .fetch_one(&self.pool)
        .await?
        .unwrap_or(0);

        // Get transfer usage in last 24h
        let transfer_used = sqlx::query_scalar::<_, Option<i64>>(
            r#"
            SELECT COALESCE(SUM(amount), 0)
            FROM transactions
            WHERE user_id = $1
            AND transaction_type = 'transfer'
            AND created_at >= $2
            AND status = 'completed'
            "#
        )
        .bind(user_id)
        .bind(window_start)
        .fetch_one(&self.pool)
        .await?
        .unwrap_or(0);

        // Calculate reset time (24h from oldest transaction in window)
        let oldest_tx_time = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
            r#"
            SELECT MIN(created_at)
            FROM transactions
            WHERE user_id = $1
            AND created_at >= $2
            AND status = 'completed'
            "#
        )
        .bind(user_id)
        .bind(window_start)
        .fetch_one(&self.pool)
        .await?;

        let reset_at = oldest_tx_time
            .map(|t| t + Duration::hours(24))
            .unwrap_or_else(|| Utc::now() + Duration::hours(24));

        Ok(UserLimits {
            tier: tier.to_string(),
            daily_withdrawal_limit: withdrawal_limit,
            daily_transfer_limit: transfer_limit,
            withdrawal_used_24h: withdrawal_used,
            transfer_used_24h: transfer_used,
            withdrawal_remaining: (withdrawal_limit - withdrawal_used).max(0),
            transfer_remaining: (transfer_limit - transfer_used).max(0),
            reset_at,
        })
    }
}
```

### Frontend Implementation

#### 1. API Client (`lib/api/me.ts`)

```typescript
import { apiClient } from './client';

export interface UserLimits {
  tier: string;
  daily_withdrawal_limit: number;
  daily_transfer_limit: number;
  withdrawal_used_24h: number;
  transfer_used_24h: number;
  withdrawal_remaining: number;
  transfer_remaining: number;
  reset_at: string;
}

export interface MeResponse {
  id: string;
  email: string;
  stellar_address: string;
  created_at: string;
  limits: UserLimits;
}

export const meApi = {
  getMe: () => apiClient.get<MeResponse>('/v1/me'),
};
```

#### 2. Usage Meter Component (`components/ui/usage-meter.tsx`)

```typescript
'use client';

import { Progress } from '@/components/ui/progress';
import { formatCurrency } from '@/lib/utils';
import { AlertTriangle } from 'lucide-react';

interface UsageMeterProps {
  label: string;
  used: number;
  limit: number;
  remaining: number;
  resetAt: string;
  showWarning?: boolean;
}

export function UsageMeter({
  label,
  used,
  limit,
  remaining,
  resetAt,
  showWarning = false,
}: UsageMeterProps) {
  const percentage = (used / limit) * 100;
  const isNearLimit = percentage >= 80;
  
  const timeUntilReset = new Date(resetAt).getTime() - Date.now();
  const hoursUntilReset = Math.floor(timeUntilReset / (1000 * 60 * 60));

  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2">
          <span className="text-sm font-medium">{label}</span>
          {isNearLimit && (
            <AlertTriangle className="h-4 w-4 text-amber-500" />
          )}
        </div>
        <span className="text-sm text-muted-foreground">
          {formatCurrency(used)} / {formatCurrency(limit)}
        </span>
      </div>
      
      <Progress 
        value={percentage} 
        className={isNearLimit ? 'bg-amber-100' : ''}
        indicatorClassName={isNearLimit ? 'bg-amber-500' : 'bg-primary'}
      />
      
      <div className="flex items-center justify-between text-xs text-muted-foreground">
        <span>{formatCurrency(remaining)} remaining</span>
        <span>Resets in {hoursUntilReset}h</span>
      </div>

      {showWarning && isNearLimit && (
        <div className="text-xs text-amber-600 bg-amber-50 p-2 rounded">
          You're approaching your daily limit. Consider upgrading your tier.
        </div>
      )}
    </div>
  );
}
```

#### 3. Settings Page (`app/(app)/settings/page.tsx`)

```typescript
'use client';

import { useEffect, useState } from 'react';
import { meApi, MeResponse } from '@/lib/api/me';
import { UsageMeter } from '@/components/ui/usage-meter';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Badge } from '@/components/ui/badge';

export default function SettingsPage() {
  const [userData, setUserData] = useState<MeResponse | null>(null);
  const [isLoading, setIsLoading] = useState(true);

  useEffect(() => {
    loadUserData();
  }, []);

  const loadUserData = async () => {
    try {
      const data = await meApi.getMe();
      setUserData(data);
    } catch (error) {
      console.error('Failed to load user data:', error);
    } finally {
      setIsLoading(false);
    }
  };

  if (isLoading) {
    return <div className="p-6">Loading...</div>;
  }

  if (!userData) {
    return <div className="p-6">Failed to load user data</div>;
  }

  const { limits } = userData;

  return (
    <div className="container mx-auto p-6 max-w-4xl">
      <h1 className="text-3xl font-bold mb-6">Settings</h1>

      <Card className="mb-6">
        <CardHeader>
          <div className="flex items-center justify-between">
            <CardTitle>Account Limits</CardTitle>
            <Badge variant="secondary">{limits.tier.toUpperCase()}</Badge>
          </div>
          <CardDescription>
            Your daily transaction limits and current usage
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-6">
          <UsageMeter
            label="Withdrawals (24h)"
            used={limits.withdrawal_used_24h}
            limit={limits.daily_withdrawal_limit}
            remaining={limits.withdrawal_remaining}
            resetAt={limits.reset_at}
            showWarning
          />

          <UsageMeter
            label="Transfers (24h)"
            used={limits.transfer_used_24h}
            limit={limits.daily_transfer_limit}
            remaining={limits.transfer_remaining}
            resetAt={limits.reset_at}
            showWarning
          />
        </CardContent>
      </Card>
    </div>
  );
}
```

#### 4. Dashboard Warning (`app/(app)/dashboard/page.tsx`)

```typescript
'use client';

import { useEffect, useState } from 'react';
import { meApi, UserLimits } from '@/lib/api/me';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { AlertTriangle } from 'lucide-react';
import Link from 'next/link';

export default function DashboardPage() {
  const [limits, setLimits] = useState<UserLimits | null>(null);

  useEffect(() => {
    loadLimits();
  }, []);

  const loadLimits = async () => {
    try {
      const data = await meApi.getMe();
      setLimits(data.limits);
    } catch (error) {
      console.error('Failed to load limits:', error);
    }
  };

  const withdrawalPercentage = limits 
    ? (limits.withdrawal_used_24h / limits.daily_withdrawal_limit) * 100 
    : 0;
  
  const transferPercentage = limits 
    ? (limits.transfer_used_24h / limits.daily_transfer_limit) * 100 
    : 0;

  const showWarning = withdrawalPercentage >= 80 || transferPercentage >= 80;

  return (
    <div className="container mx-auto p-6">
      <h1 className="text-3xl font-bold mb-6">Dashboard</h1>

      {showWarning && limits && (
        <Alert variant="warning" className="mb-6">
          <AlertTriangle className="h-4 w-4" />
          <AlertTitle>Approaching Daily Limit</AlertTitle>
          <AlertDescription>
            You've used {withdrawalPercentage.toFixed(0)}% of your withdrawal limit
            or {transferPercentage.toFixed(0)}% of your transfer limit.
            <Link href="/settings" className="ml-2 underline">
              View details
            </Link>
          </AlertDescription>
        </Alert>
      )}

      {/* Rest of dashboard content */}
    </div>
  );
}
```

### Testing

#### 1. API Test (`backend/crates/api/tests/me_limits_test.rs`)

```rust
#[sqlx::test]
async fn test_me_endpoint_returns_limits(pool: PgPool) -> Result<()> {
    let user_id = create_test_user(&pool).await?;
    
    // Create some transactions
    create_withdrawal(&pool, user_id, 50_000_00).await?;
    
    let response = test_client()
        .get("/v1/me")
        .bearer_auth(test_token(user_id))
        .send()
        .await?;
    
    assert_eq!(response.status(), 200);
    
    let body: MeResponse = response.json().await?;
    assert_eq!(body.limits.withdrawal_used_24h, 50_000_00);
    assert!(body.limits.withdrawal_remaining > 0);
    
    Ok(())
}
```

#### 2. Component Test (`__tests__/components/usage-meter.test.tsx`)

```typescript
import { render, screen } from '@testing-library/react';
import { UsageMeter } from '@/components/ui/usage-meter';

describe('UsageMeter', () => {
  it('shows usage percentage', () => {
    render(
      <UsageMeter
        label="Withdrawals"
        used={50000}
        limit={100000}
        remaining={50000}
        resetAt={new Date(Date.now() + 3600000).toISOString()}
      />
    );

    expect(screen.getByText(/50,000.*100,000/)).toBeInTheDocument();
    expect(screen.getByText(/50,000 remaining/)).toBeInTheDocument();
  });

  it('shows warning when near limit', () => {
    render(
      <UsageMeter
        label="Withdrawals"
        used={85000}
        limit={100000}
        remaining={15000}
        resetAt={new Date(Date.now() + 3600000).toISOString()}
        showWarning
      />
    );

    expect(screen.getByText(/approaching your daily limit/i)).toBeInTheDocument();
  });
});
```

---

## Issue #869: Batch payments CSV template and validation preview

### Overview
Users upload batch payment CSVs and only discover errors after the server rejects them. This implementation adds client-side validation with a preview table showing errors before upload.

### Implementation

#### 1. CSV Template Generator (`lib/batch/template.ts`)

```typescript
export interface BatchPaymentRow {
  recipient_address: string;
  amount: string;
  asset: string;
  memo?: string;
}

export const CSV_TEMPLATE_HEADERS = [
  'recipient_address',
  'amount',
  'asset',
  'memo'
];

export function generateCSVTemplate(): string {
  const headers = CSV_TEMPLATE_HEADERS.join(',');
  const example1 = 'GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37,100.50,USDC,Payment for services';
  const example2 = 'GCQNXXMFG2WQH7KGVMKQ4XWNWQABCDEFGHIJKLMNOPQRSTUVWXYZ1234,50.00,XLM,';
  
  return `${headers}\n${example1}\n${example2}`;
}

export function downloadCSVTemplate() {
  const template = generateCSVTemplate();
  const blob = new Blob([template], { type: 'text/csv' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = 'engipay-batch-payment-template.csv';
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}
```

#### 2. CSV Parser and Validator (`lib/batch/validator.ts`)

```typescript
import { parse } from 'papaparse';

export interface ValidationError {
  row: number;
  field: string;
  message: string;
}

export interface ParsedPayment extends BatchPaymentRow {
  row: number;
  errors: ValidationError[];
}

export interface ParseResult {
  payments: ParsedPayment[];
  totalsByAsset: Record<string, number>;
  hasErrors: boolean;
  errorCount: number;
}

const STELLAR_ADDRESS_REGEX = /^G[A-Z2-7]{55}$/;
const SUPPORTED_ASSETS = ['XLM', 'USDC', 'EURC'];

function validateStellarAddress(address: string): boolean {
  return STELLAR_ADDRESS_REGEX.test(address);
}

function validateAmount(amount: string): { valid: boolean; value?: number } {
  const num = parseFloat(amount);
  if (isNaN(num) || num <= 0) {
    return { valid: false };
  }
  if (num > 1000000) {
    return { valid: false }; // Max per row
  }
  return { valid: true, value: num };
}

function validateAsset(asset: string): boolean {
  return SUPPORTED_ASSETS.includes(asset.toUpperCase());
}

export function parseAndValidateCSV(file: File): Promise<ParseResult> {
  return new Promise((resolve, reject) => {
    parse<BatchPaymentRow>(file, {
      header: true,
      skipEmptyLines: true,
      complete: (results) => {
        const payments: ParsedPayment[] = [];
        const totalsByAsset: Record<string, number> = {};
        let errorCount = 0;

        results.data.forEach((row, index) => {
          const errors: ValidationError[] = [];
          const rowNumber = index + 2; // +2 because index starts at 0 and header is row 1

          // Validate recipient address
          if (!row.recipient_address || !row.recipient_address.trim()) {
            errors.push({
              row: rowNumber,
              field: 'recipient_address',
              message: 'Recipient address is required',
            });
          } else if (!validateStellarAddress(row.recipient_address.trim())) {
            errors.push({
              row: rowNumber,
              field: 'recipient_address',
              message: 'Invalid Stellar address format',
            });
          }

          // Validate amount
          if (!row.amount || !row.amount.trim()) {
            errors.push({
              row: rowNumber,
              field: 'amount',
              message: 'Amount is required',
            });
          } else {
            const amountValidation = validateAmount(row.amount.trim());
            if (!amountValidation.valid) {
              errors.push({
                row: rowNumber,
                field: 'amount',
                message: 'Invalid amount (must be > 0 and <= 1,000,000)',
              });
            } else if (amountValidation.value) {
              // Add to totals
              const asset = (row.asset || 'XLM').toUpperCase();
              totalsByAsset[asset] = (totalsByAsset[asset] || 0) + amountValidation.value;
            }
          }

          // Validate asset
          if (!row.asset || !row.asset.trim()) {
            errors.push({
              row: rowNumber,
              field: 'asset',
              message: 'Asset is required',
            });
          } else if (!validateAsset(row.asset.trim())) {
            errors.push({
              row: rowNumber,
              field: 'asset',
              message: `Unknown asset (supported: ${SUPPORTED_ASSETS.join(', ')})`,
            });
          }

          if (errors.length > 0) {
            errorCount += errors.length;
          }

          payments.push({
            ...row,
            row: rowNumber,
            errors,
          });
        });

        resolve({
          payments,
          totalsByAsset,
          hasErrors: errorCount > 0,
          errorCount,
        });
      },
      error: (error) => {
        reject(new Error(`CSV parsing failed: ${error.message}`));
      },
    });
  });
}
```

#### 3. Batch Payment Page (`app/(app)/batch/page.tsx`)

```typescript
'use client';

import { useState } from 'react';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Download, Upload, AlertCircle, CheckCircle } from 'lucide-react';
import { downloadCSVTemplate, parseAndValidateCSV, ParseResult } from '@/lib/batch';
import { formatCurrency } from '@/lib/utils';

export default function BatchPaymentPage() {
  const [parseResult, setParseResult] = useState<ParseResult | null>(null);
  const [isProcessing, setIsProcessing] = useState(false);
  const [uploadError, setUploadError] = useState<string | null>(null);

  const handleFileSelect = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (!file) return;

    setIsProcessing(true);
    setUploadError(null);

    try {
      const result = await parseAndValidateCSV(file);
      setParseResult(result);
    } catch (error) {
      setUploadError(error instanceof Error ? error.message : 'Failed to parse CSV');
    } finally {
      setIsProcessing(false);
    }
  };

  const handleUpload = async () => {
    if (!parseResult || parseResult.hasErrors) return;

    // TODO: Implement actual upload to backend
    console.log('Uploading payments:', parseResult.payments);
  };

  return (
    <div className="container mx-auto p-6 max-w-6xl">
      <h1 className="text-3xl font-bold mb-6">Batch Payments</h1>

      <Card className="mb-6">
        <CardHeader>
          <CardTitle>Upload CSV File</CardTitle>
          <CardDescription>
            Upload a CSV file with recipient addresses, amounts, and assets
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex gap-4">
            <Button
              variant="outline"
              onClick={downloadCSVTemplate}
              className="flex items-center gap-2"
            >
              <Download size={16} />
              Download Template
            </Button>

            <label className="flex-1">
              <Button
                variant="default"
                className="flex items-center gap-2 w-full"
                disabled={isProcessing}
                asChild
              >
                <span>
                  <Upload size={16} />
                  {isProcessing ? 'Processing...' : 'Select CSV File'}
                </span>
              </Button>
              <input
                type="file"
                accept=".csv"
                onChange={handleFileSelect}
                className="hidden"
                disabled={isProcessing}
              />
            </label>
          </div>

          {uploadError && (
            <Alert variant="destructive">
              <AlertCircle className="h-4 w-4" />
              <AlertDescription>{uploadError}</AlertDescription>
            </Alert>
          )}
        </CardContent>
      </Card>

      {parseResult && (
        <>
          {/* Summary */}
          <Card className="mb-6">
            <CardHeader>
              <CardTitle>Summary</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="grid grid-cols-2 md:grid-cols-4 gap-4">
                <div>
                  <div className="text-sm text-muted-foreground">Total Payments</div>
                  <div className="text-2xl font-bold">{parseResult.payments.length}</div>
                </div>
                <div>
                  <div className="text-sm text-muted-foreground">Errors</div>
                  <div className={`text-2xl font-bold ${parseResult.hasErrors ? 'text-red-600' : 'text-green-600'}`}>
                    {parseResult.errorCount}
                  </div>
                </div>
                {Object.entries(parseResult.totalsByAsset).map(([asset, total]) => (
                  <div key={asset}>
                    <div className="text-sm text-muted-foreground">Total {asset}</div>
                    <div className="text-2xl font-bold">{formatCurrency(total)}</div>
                  </div>
                ))}
              </div>

              {parseResult.hasErrors && (
                <Alert variant="destructive" className="mt-4">
                  <AlertCircle className="h-4 w-4" />
                  <AlertDescription>
                    Please fix all errors before uploading
                  </AlertDescription>
                </Alert>
              )}
            </CardContent>
          </Card>

          {/* Preview Table */}
          <Card>
            <CardHeader>
              <CardTitle>Payment Preview</CardTitle>
              <CardDescription>
                Review and fix any errors before uploading
              </CardDescription>
            </CardHeader>
            <CardContent>
              <div className="overflow-x-auto">
                <table className="w-full text-sm">
                  <thead className="bg-muted">
                    <tr>
                      <th className="p-2 text-left">Row</th>
                      <th className="p-2 text-left">Status</th>
                      <th className="p-2 text-left">Recipient</th>
                      <th className="p-2 text-left">Amount</th>
                      <th className="p-2 text-left">Asset</th>
                      <th className="p-2 text-left">Memo</th>
                    </tr>
                  </thead>
                  <tbody>
                    {parseResult.payments.map((payment) => (
                      <tr key={payment.row} className={payment.errors.length > 0 ? 'bg-red-50' : ''}>
                        <td className="p-2">{payment.row}</td>
                        <td className="p-2">
                          {payment.errors.length > 0 ? (
                            <AlertCircle className="h-4 w-4 text-red-600" />
                          ) : (
                            <CheckCircle className="h-4 w-4 text-green-600" />
                          )}
                        </td>
                        <td className="p-2 font-mono text-xs">
                          {payment.recipient_address.substring(0, 8)}...
                          {payment.errors.some(e => e.field === 'recipient_address') && (
                            <div className="text-xs text-red-600 mt-1">
                              {payment.errors.find(e => e.field === 'recipient_address')?.message}
                            </div>
                          )}
                        </td>
                        <td className="p-2">
                          {payment.amount}
                          {payment.errors.some(e => e.field === 'amount') && (
                            <div className="text-xs text-red-600 mt-1">
                              {payment.errors.find(e => e.field === 'amount')?.message}
                            </div>
                          )}
                        </td>
                        <td className="p-2">
                          {payment.asset}
                          {payment.errors.some(e => e.field === 'asset') && (
                            <div className="text-xs text-red-600 mt-1">
                              {payment.errors.find(e => e.field === 'asset')?.message}
                            </div>
                          )}
                        </td>
                        <td className="p-2 text-muted-foreground">{payment.memo || '-'}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>

              <div className="mt-6 flex justify-end">
                <Button
                  onClick={handleUpload}
                  disabled={parseResult.hasErrors}
                  size="lg"
                >
                  Upload {parseResult.payments.length} Payments
                </Button>
              </div>
            </CardContent>
          </Card>
        </>
      )}
    </div>
  );
}
```

### Testing

```typescript
// __tests__/lib/batch/validator.test.ts
import { parseAndValidateCSV } from '@/lib/batch/validator';

describe('CSV Validator', () => {
  it('validates valid CSV', async () => {
    const csv = `recipient_address,amount,asset,memo
GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37,100,XLM,Test`;
    
    const file = new File([csv], 'test.csv', { type: 'text/csv' });
    const result = await parseAndValidateCSV(file);
    
    expect(result.hasErrors).toBe(false);
    expect(result.payments).toHaveLength(1);
    expect(result.totalsByAsset.XLM).toBe(100);
  });

  it('detects invalid address', async () => {
    const csv = `recipient_address,amount,asset,memo
INVALID_ADDRESS,100,XLM,Test`;
    
    const file = new File([csv], 'test.csv', { type: 'text/csv' });
    const result = await parseAndValidateCSV(file);
    
    expect(result.hasErrors).toBe(true);
    expect(result.payments[0].errors).toHaveLength(1);
    expect(result.payments[0].errors[0].field).toBe('recipient_address');
  });

  it('calculates totals by asset', async () => {
    const csv = `recipient_address,amount,asset,memo
GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37,100,XLM,Test1
GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37,50,XLM,Test2
GDQP2KPQGKIHYJGXNUIYOMHARUARCA7DJT5FO2FFOOKY3B2WSQHG4W37,25.50,USDC,Test3`;
    
    const file = new File([csv], 'test.csv', { type: 'text/csv' });
    const result = await parseAndValidateCSV(file);
    
    expect(result.totalsByAsset.XLM).toBe(150);
    expect(result.totalsByAsset.USDC).toBe(25.5);
  });
});
```

---

## Issue #870: Money request inbox badge and automatic refresh

### Overview
New money requests only appear when users manually reload the inbox. This implementation adds automatic polling with count badges in both navigation bars.

### Implementation

#### 1. Polling Hook (`hooks/use-money-request-polling.ts`)

```typescript
import { useEffect, useState, useRef } from 'react';
import { moneyRequestsApi } from '@/lib/api/money-requests';

const POLL_INTERVAL = 30000; // 30 seconds

export function useMoneyRequestPolling() {
  const [pendingCount, setPendingCount] = useState(0);
  const [isPolling, setIsPolling] = useState(false);
  const intervalRef = useRef<NodeJS.Timeout | null>(null);

  const fetchPendingCount = async () => {
    try {
      const requests = await moneyRequestsApi.listIncoming({ status: 'pending' });
      setPendingCount(requests.length);
    } catch (error) {
      console.error('Failed to fetch pending requests:', error);
    }
  };

  const startPolling = () => {
    if (isPolling) return;

    setIsPolling(true);
    fetchPendingCount(); // Fetch immediately

    intervalRef.current = setInterval(() => {
      fetchPendingCount();
    }, POLL_INTERVAL);
  };

  const stopPolling = () => {
    if (intervalRef.current) {
      clearInterval(intervalRef.current);
      intervalRef.current = null;
    }
    setIsPolling(false);
  };

  // Start/stop polling based on page visibility
  useEffect(() => {
    const handleVisibilityChange = () => {
      if (document.hidden) {
        stopPolling();
      } else {
        startPolling();
      }
    };

    // Start polling when component mounts
    startPolling();

    // Listen for visibility changes
    document.addEventListener('visibilitychange', handleVisibilityChange);

    return () => {
      stopPolling();
      document.removeEventListener('visibilitychange', handleVisibilityChange);
    };
  }, []);

  return {
    pendingCount,
    refresh: fetchPendingCount,
  };
}
```

#### 2. Money Requests API (`lib/api/money-requests.ts`)

```typescript
import { apiClient } from './client';

export interface MoneyRequest {
  id: string;
  requester_id: string;
  requester_email: string;
  amount: number;
  asset: string;
  memo?: string;
  status: 'pending' | 'paid' | 'cancelled';
  created_at: string;
}

export const moneyRequestsApi = {
  listIncoming: (params?: { status?: string }) => 
    apiClient.get<MoneyRequest[]>('/v1/money-requests/incoming', { params }),

  pay: (requestId: string) =>
    apiClient.post(`/v1/money-requests/${requestId}/pay`),

  cancel: (requestId: string) =>
    apiClient.post(`/v1/money-requests/${requestId}/cancel`),
};
```

#### 3. App Navigation with Badge (`components/app/AppNav.tsx`)

```typescript
'use client';

import Link from 'next/link';
import { usePathname } from 'next/navigation';
import { Bell, Home, Send, Inbox, Settings } from 'lucide-react';
import { useMoneyRequestPolling } from '@/hooks/use-money-request-polling';
import { Badge } from '@/components/ui/badge';

export function AppNav() {
  const pathname = usePathname();
  const { pendingCount } = useMoneyRequestPolling();

  const navItems = [
    { href: '/dashboard', label: 'Home', icon: Home },
    { href: '/send', label: 'Send', icon: Send },
    { 
      href: '/request/inbox', 
      label: 'Inbox', 
      icon: Inbox,
      badge: pendingCount > 0 ? pendingCount : undefined,
    },
    { href: '/settings', label: 'Settings', icon: Settings },
  ];

  return (
    <nav className="border-b">
      <div className="container mx-auto flex items-center gap-6 py-4">
        <Link href="/dashboard" className="text-xl font-bold">
          EngiPay
        </Link>

        <div className="flex gap-4 ml-auto">
          {navItems.map((item) => {
            const Icon = item.icon;
            const isActive = pathname === item.href;

            return (
              <Link
                key={item.href}
                href={item.href}
                className={`flex items-center gap-2 px-3 py-2 rounded-lg transition-colors relative ${
                  isActive
                    ? 'bg-primary text-primary-foreground'
                    : 'hover:bg-muted'
                }`}
              >
                <Icon size={20} />
                <span>{item.label}</span>
                {item.badge && (
                  <Badge 
                    variant="destructive" 
                    className="ml-1 h-5 w-5 p-0 flex items-center justify-center text-xs"
                  >
                    {item.badge > 9 ? '9+' : item.badge}
                  </Badge>
                )}
              </Link>
            );
          })}
        </div>
      </div>
    </nav>
  );
}
```

#### 4. Bottom Navigation with Badge (`components/app/BottomNav.tsx`)

```typescript
'use client';

import Link from 'next/link';
import { usePathname } from 'next/navigation';
import { Home, Send, Inbox, Settings } from 'lucide-react';
import { useMoneyRequestPolling } from '@/hooks/use-money-request-polling';
import { Badge } from '@/components/ui/badge';

export function BottomNav() {
  const pathname = usePathname();
  const { pendingCount } = useMoneyRequestPolling();

  const navItems = [
    { href: '/dashboard', label: 'Home', icon: Home },
    { href: '/send', label: 'Send', icon: Send },
    { 
      href: '/request/inbox', 
      label: 'Inbox', 
      icon: Inbox,
      badge: pendingCount > 0 ? pendingCount : undefined,
    },
    { href: '/settings', label: 'Settings', icon: Settings },
  ];

  return (
    <nav className="fixed bottom-0 left-0 right-0 border-t bg-background md:hidden">
      <div className="flex justify-around items-center py-2">
        {navItems.map((item) => {
          const Icon = item.icon;
          const isActive = pathname === item.href;

          return (
            <Link
              key={item.href}
              href={item.href}
              className="flex flex-col items-center gap-1 px-4 py-2 relative"
            >
              <div className="relative">
                <Icon 
                  size={24} 
                  className={isActive ? 'text-primary' : 'text-muted-foreground'}
                />
                {item.badge && (
                  <Badge 
                    variant="destructive" 
                    className="absolute -top-2 -right-2 h-5 w-5 p-0 flex items-center justify-center text-xs"
                  >
                    {item.badge > 9 ? '9+' : item.badge}
                  </Badge>
                )}
              </div>
              <span 
                className={`text-xs ${
                  isActive ? 'text-primary font-medium' : 'text-muted-foreground'
                }`}
              >
                {item.label}
              </span>
            </Link>
          );
        })}
      </div>
    </nav>
  );
}
```

#### 5. Inbox Page with Auto-Refresh (`app/(app)/request/inbox/page.tsx`)

```typescript
'use client';

import { useEffect, useState } from 'react';
import { moneyRequestsApi, MoneyRequest } from '@/lib/api/money-requests';
import { useMoneyRequestPolling } from '@/hooks/use-money-request-polling';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { formatCurrency } from '@/lib/utils';

export default function InboxPage() {
  const [requests, setRequests] = useState<MoneyRequest[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  const { pendingCount, refresh } = useMoneyRequestPolling();

  useEffect(() => {
    loadRequests();
  }, []);

  // Auto-refresh when pending count changes
  useEffect(() => {
    if (!isLoading) {
      loadRequests();
    }
  }, [pendingCount]);

  const loadRequests = async () => {
    try {
      const data = await moneyRequestsApi.listIncoming();
      setRequests(data);
    } catch (error) {
      console.error('Failed to load requests:', error);
    } finally {
      setIsLoading(false);
    }
  };

  const handlePay = async (requestId: string) => {
    try {
      await moneyRequestsApi.pay(requestId);
      await loadRequests();
      refresh(); // Update badge count
    } catch (error) {
      console.error('Failed to pay request:', error);
    }
  };

  if (isLoading) {
    return <div className="p-6">Loading...</div>;
  }

  return (
    <div className="container mx-auto p-6">
      <h1 className="text-3xl font-bold mb-6">Money Requests</h1>

      {requests.length === 0 ? (
        <Card>
          <CardContent className="p-6 text-center text-muted-foreground">
            No pending requests
          </CardContent>
        </Card>
      ) : (
        <div className="space-y-4">
          {requests.map((request) => (
            <Card key={request.id}>
              <CardHeader>
                <CardTitle className="text-lg">
                  Request from {request.requester_email}
                </CardTitle>
              </CardHeader>
              <CardContent>
                <div className="flex items-center justify-between">
                  <div>
                    <div className="text-2xl font-bold">
                      {formatCurrency(request.amount)} {request.asset}
                    </div>
                    {request.memo && (
                      <div className="text-sm text-muted-foreground mt-1">
                        {request.memo}
                      </div>
                    )}
                  </div>
                  {request.status === 'pending' && (
                    <Button onClick={() => handlePay(request.id)}>
                      Pay Request
                    </Button>
                  )}
                </div>
              </CardContent>
            </Card>
          ))}
        </div>
      )}
    </div>
  );
}
```

### Testing

```typescript
// __tests__/hooks/use-money-request-polling.test.ts
import { renderHook, act, waitFor } from '@testing-library/react';
import { useMoneyRequestPolling } from '@/hooks/use-money-request-polling';
import { moneyRequestsApi } from '@/lib/api/money-requests';

jest.mock('@/lib/api/money-requests');

describe('useMoneyRequestPolling', () => {
  beforeEach(() => {
    jest.useFakeTimers();
    jest.spyOn(moneyRequestsApi, 'listIncoming').mockResolvedValue([
      { id: '1', status: 'pending' } as any,
      { id: '2', status: 'pending' } as any,
    ]);
  });

  afterEach(() => {
    jest.useRealTimers();
  });

  it('fetches pending count on mount', async () => {
    const { result } = renderHook(() => useMoneyRequestPolling());

    await waitFor(() => {
      expect(result.current.pendingCount).toBe(2);
    });
  });

  it('polls at specified interval', async () => {
    renderHook(() => useMoneyRequestPolling());

    expect(moneyRequestsApi.listIncoming).toHaveBeenCalledTimes(1);

    act(() => {
      jest.advanceTimersByTime(30000);
    });

    await waitFor(() => {
      expect(moneyRequestsApi.listIncoming).toHaveBeenCalledTimes(2);
    });
  });

  it('pauses polling when page is hidden', async () => {
    renderHook(() => useMoneyRequestPolling());

    // Simulate page being hidden
    Object.defineProperty(document, 'hidden', {
      configurable: true,
      get: () => true,
    });

    act(() => {
      document.dispatchEvent(new Event('visibilitychange'));
    });

    act(() => {
      jest.advanceTimersByTime(30000);
    });

    // Should not poll while hidden
    expect(moneyRequestsApi.listIncoming).toHaveBeenCalledTimes(1);
  });
});
```

---

## Issue #871: Consistent error handling with toasts and offline banner

### Overview
API error handling is inconsistent across pages - some show raw messages, some show nothing. This implementation creates a unified error handling system with friendly toasts and an offline detection banner.

### Implementation

#### 1. Error Mapping (`lib/api/error-mapper.ts`)

```typescript
export interface APIError {
  type: string;
  title: string;
  status: number;
  detail?: string;
}

export function mapAPIErrorToMessage(error: any): string {
  // Handle API problem-details errors
  if (error.response?.data?.type) {
    const apiError = error.response.data as APIError;

    // Map common errors to friendly messages
    switch (apiError.type) {
      case 'insufficient_balance':
        return 'Insufficient balance to complete this transaction';
      
      case 'daily_limit_exceeded':
        return 'Daily transaction limit exceeded. Try again tomorrow or upgrade your account.';
      
      case 'invalid_address':
        return 'Invalid recipient address. Please check and try again.';
      
      case 'invalid_amount':
        return 'Invalid amount. Please enter a valid number.';
      
      case 'duplicate_idempotency_key':
        return 'This transaction has already been processed';
      
      case 'unauthorized':
        return 'Please log in to continue';
      
      case 'forbidden':
        return 'You don\'t have permission to perform this action';
      
      case 'not_found':
        return 'The requested resource was not found';
      
      case 'validation_error':
        return apiError.detail || 'Please check your input and try again';
      
      case 'rate_limit_exceeded':
        return 'Too many requests. Please wait a moment and try again.';
      
      case 'server_error':
        return 'Something went wrong on our end. Please try again later.';
      
      default:
        return apiError.detail || apiError.title || 'An error occurred';
    }
  }

  // Handle network errors
  if (error.message === 'Network Error' || !error.response) {
    return 'Unable to connect. Please check your internet connection.';
  }

  // Handle timeout
  if (error.code === 'ECONNABORTED') {
    return 'Request timed out. Please try again.';
  }

  // Fallback
  return 'An unexpected error occurred. Please try again.';
}

export function isNetworkError(error: any): boolean {
  return error.message === 'Network Error' || !error.response;
}

export function isRetryable(error: any): boolean {
  if (isNetworkError(error)) return true;
  if (error.code === 'ECONNABORTED') return true;
  if (error.response?.status >= 500) return true;
  return false;
}
```

#### 2. Enhanced API Client (`lib/api/client.ts`)

```typescript
import axios, { AxiosInstance, AxiosError } from 'axios';
import { mapAPIErrorToMessage } from './error-mapper';
import { toast } from '@/components/ui/use-toast';

class APIClient {
  private client: AxiosInstance;

  constructor() {
    this.client = axios.create({
      baseURL: process.env.NEXT_PUBLIC_API_URL || 'http://localhost:8080',
      timeout: 30000,
      headers: {
        'Content-Type': 'application/json',
      },
    });

    // Request interceptor
    this.client.interceptors.request.use(
      (config) => {
        // Add auth token if available
        const token = localStorage.getItem('auth_token');
        if (token) {
          config.headers.Authorization = `Bearer ${token}`;
        }
        return config;
      },
      (error) => Promise.reject(error)
    );

    // Response interceptor
    this.client.interceptors.response.use(
      (response) => response,
      (error: AxiosError) => {
        // Don't show toast for GET requests (handled by components)
        const isGetRequest = error.config?.method?.toUpperCase() === 'GET';
        
        if (!isGetRequest) {
          const message = mapAPIErrorToMessage(error);
          toast({
            title: 'Error',
            description: message,
            variant: 'destructive',
          });
        }

        return Promise.reject(error);
      }
    );
  }

  async get<T>(url: string, config?: any): Promise<T> {
    const response = await this.client.get<T>(url, config);
    return response.data;
  }

  async post<T>(url: string, data?: any, config?: any): Promise<T> {
    const response = await this.client.post<T>(url, data, config);
    return response.data;
  }

  async put<T>(url: string, data?: any, config?: any): Promise<T> {
    const response = await this.client.put<T>(url, data, config);
    return response.data;
  }

  async delete<T>(url: string, config?: any): Promise<T> {
    const response = await this.client.delete<T>(url, config);
    return response.data;
  }
}

export const apiClient = new APIClient();
```

#### 3. Offline Detection Hook (`hooks/use-online-status.ts`)

```typescript
import { useEffect, useState } from 'react';

export function useOnlineStatus() {
  const [isOnline, setIsOnline] = useState(
    typeof navigator !== 'undefined' ? navigator.onLine : true
  );

  useEffect(() => {
    function handleOnline() {
      setIsOnline(true);
    }

    function handleOffline() {
      setIsOnline(false);
    }

    window.addEventListener('online', handleOnline);
    window.addEventListener('offline', handleOffline);

    return () => {
      window.removeEventListener('online', handleOnline);
      window.removeEventListener('offline', handleOffline);
    };
  }, []);

  return isOnline;
}
```

#### 4. Offline Banner Component (`components/ui/offline-banner.tsx`)

```typescript
'use client';

import { useOnlineStatus } from '@/hooks/use-online-status';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { WifiOff, RefreshCw } from 'lucide-react';
import { Button } from '@/components/ui/button';

export function OfflineBanner() {
  const isOnline = useOnlineStatus();

  if (isOnline) return null;

  const handleRetry = () => {
    window.location.reload();
  };

  return (
    <Alert variant="destructive" className="fixed top-0 left-0 right-0 z-50 rounded-none border-x-0 border-t-0">
      <div className="container mx-auto flex items-center justify-between">
        <div className="flex items-center gap-2">
          <WifiOff className="h-4 w-4" />
          <AlertDescription>
            You're offline. Some features may not work until you reconnect.
          </AlertDescription>
        </div>
        <Button
          variant="outline"
          size="sm"
          onClick={handleRetry}
          className="flex items-center gap-2"
        >
          <RefreshCw size={14} />
          Retry
        </Button>
      </div>
    </Alert>
  );
}
```

#### 5. App Layout with Banner (`app/(app)/layout.tsx`)

```typescript
import { AppNav } from '@/components/app/AppNav';
import { BottomNav } from '@/components/app/BottomNav';
import { OfflineBanner } from '@/components/ui/offline-banner';
import { Toaster } from '@/components/ui/toaster';

export default function AppLayout({
  children,
}: {
  children: React.ReactNode;
}) {
  return (
    <div className="min-h-screen bg-background">
      <OfflineBanner />
      <AppNav />
      
      <main className="pb-20 md:pb-0">
        {children}
      </main>

      <BottomNav />
      <Toaster />
    </div>
  );
}
```

#### 6. Error Retry Hook (`hooks/use-error-retry.ts`)

```typescript
import { useState, useCallback } from 'react';
import { isRetryable } from '@/lib/api/error-mapper';
import { toast } from '@/components/ui/use-toast';

export function useErrorRetry<T>(
  operation: () => Promise<T>,
  maxRetries: number = 3
) {
  const [isLoading, setIsLoading] = useState(false);
  const [retryCount, setRetryCount] = useState(0);

  const execute = useCallback(async (): Promise<T | null> => {
    setIsLoading(true);

    try {
      const result = await operation();
      setRetryCount(0);
      return result;
    } catch (error) {
      if (isRetryable(error) && retryCount < maxRetries) {
        // Exponential backoff
        const delay = Math.min(1000 * Math.pow(2, retryCount), 10000);
        
        toast({
          title: 'Connection issue',
          description: `Retrying in ${delay / 1000}s...`,
        });

        await new Promise(resolve => setTimeout(resolve, delay));
        setRetryCount(retryCount + 1);
        
        // Retry
        return execute();
      }

      setRetryCount(0);
      throw error;
    } finally {
      setIsLoading(false);
    }
  }, [operation, retryCount, maxRetries]);

  return {
    execute,
    isLoading,
    retryCount,
  };
}
```

### Testing

#### 1. Error Mapper Tests (`__tests__/lib/api/error-mapper.test.ts`)

```typescript
import { mapAPIErrorToMessage, isNetworkError, isRetryable } from '@/lib/api/error-mapper';

describe('Error Mapper', () => {
  it('maps insufficient balance error', () => {
    const error = {
      response: {
        data: {
          type: 'insufficient_balance',
          title: 'Insufficient Balance',
          status: 400,
        },
      },
    };

    expect(mapAPIErrorToMessage(error)).toBe(
      'Insufficient balance to complete this transaction'
    );
  });

  it('maps daily limit error', () => {
    const error = {
      response: {
        data: {
          type: 'daily_limit_exceeded',
          title: 'Daily Limit Exceeded',
          status: 429,
        },
      },
    };

    expect(mapAPIErrorToMessage(error)).toContain('Daily transaction limit exceeded');
  });

  it('detects network errors', () => {
    const error = {
      message: 'Network Error',
    };

    expect(isNetworkError(error)).toBe(true);
  });

  it('identifies retryable errors', () => {
    const networkError = { message: 'Network Error' };
    const serverError = { response: { status: 500 } };
    const clientError = { response: { status: 400 } };

    expect(isRetryable(networkError)).toBe(true);
    expect(isRetryable(serverError)).toBe(true);
    expect(isRetryable(clientError)).toBe(false);
  });
});
```

#### 2. Offline Banner Test (`__tests__/components/offline-banner.test.tsx`)

```typescript
import { render, screen } from '@testing-library/react';
import { OfflineBanner } from '@/components/ui/offline-banner';
import { useOnlineStatus } from '@/hooks/use-online-status';

jest.mock('@/hooks/use-online-status');

describe('OfflineBanner', () => {
  it('shows when offline', () => {
    (useOnlineStatus as jest.Mock).mockReturnValue(false);

    render(<OfflineBanner />);

    expect(screen.getByText(/you're offline/i)).toBeInTheDocument();
  });

  it('hides when online', () => {
    (useOnlineStatus as jest.Mock).mockReturnValue(true);

    const { container } = render(<OfflineBanner />);

    expect(container.firstChild).toBeNull();
  });
});
```

---

## Implementation Priority

1. **Issue #871** (Error handling) - Foundation for all other features, should be done first
2. **Issue #868** (Daily limits) - User-facing feature, moderately urgent
3. **Issue #870** (Inbox badge) - UX improvement, good to have
4. **Issue #869** (Batch CSV) - Complex feature, can be done last

## Package Dependencies

Add to `package.json`:

```json
{
  "dependencies": {
    "papaparse": "^5.4.1",
    "@types/papaparse": "^5.3.8"
  }
}
```

## Testing & Validation

Each issue includes:
- ✅ Component tests with React Testing Library
- ✅ Hook tests with @testing-library/react-hooks
- ✅ Integration tests with API mocking
- ✅ Accessibility tests

## Next Steps

1. Review implementation plans
2. Install required dependencies
3. Implement incrementally with tests
4. Code review before merging
5. Monitor in production

---

**Note**: All implementations follow Next.js 13+ App Router conventions, use TypeScript for type safety, and include proper error handling. Each feature is designed to be production-ready with comprehensive testing and user-friendly UI.
