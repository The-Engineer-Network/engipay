# Implementation Notes for Issues #873, #874, #875

This document provides implementation guidance for the remaining backend-heavy issues assigned to Dorcyben-dev.

---

## Issue #873: Session Management (List and Revoke)

### Database Migration ✅
- **File**: `backend/migrations/0020_sessions.sql`
- **Status**: Complete
- **Tables**: `sessions` table with device metadata, timestamps, and token JTIs

### Backend Implementation (Rust)

#### 1. Session Model (`backend/crates/api/src/auth/session.rs`)

```rust
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Session {
    pub id: Uuid,
    pub user_id: Uuid,
    pub device_label: Option<String>,
    pub user_agent: Option<String>,
    pub ip_address: Option<std::net::IpAddr>,
    pub ip_country: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub access_token_jti: Uuid,
    pub refresh_token_jti: Option<Uuid>,
}

impl Session {
    /// Check if session is currently active
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none() && self.expires_at > Utc::now()
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateSessionParams {
    pub user_id: Uuid,
    pub device_label: Option<String>,
    pub user_agent: Option<String>,
    pub ip_address: Option<std::net::IpAddr>,
    pub ip_country: Option<String>,
    pub access_token_jti: Uuid,
    pub refresh_token_jti: Option<Uuid>,
    pub expires_at: DateTime<Utc>,
}
```

#### 2. Session Service (`backend/crates/api/src/services/session_service.rs`)

```rust
use sqlx::PgPool;
use uuid::Uuid;
use crate::auth::session::{Session, CreateSessionParams};
use crate::error::ApiError;

pub struct SessionService {
    pool: PgPool,
}

impl SessionService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Create a new session record when issuing tokens
    pub async fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> Result<Session, ApiError> {
        let session = sqlx::query_as::<_, Session>(
            r#"
            INSERT INTO sessions (
                user_id, device_label, user_agent, ip_address, ip_country,
                access_token_jti, refresh_token_jti, expires_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            RETURNING *
            "#,
        )
        .bind(params.user_id)
        .bind(params.device_label)
        .bind(params.user_agent)
        .bind(params.ip_address)
        .bind(params.ip_country)
        .bind(params.access_token_jti)
        .bind(params.refresh_token_jti)
        .bind(params.expires_at)
        .fetch_one(&self.pool)
        .await?;

        Ok(session)
    }

    /// List all active sessions for a user
    pub async fn list_user_sessions(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<Session>, ApiError> {
        let sessions = sqlx::query_as::<_, Session>(
            r#"
            SELECT * FROM sessions
            WHERE user_id = $1
              AND revoked_at IS NULL
              AND expires_at > NOW()
            ORDER BY last_used_at DESC
            "#,
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(sessions)
    }

    /// Revoke a specific session by ID
    pub async fn revoke_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<(), ApiError> {
        let result = sqlx::query(
            r#"
            UPDATE sessions
            SET revoked_at = NOW()
            WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL
            "#,
        )
        .bind(session_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Err(ApiError::NotFound("Session not found or already revoked"));
        }

        Ok(())
    }

    /// Revoke all sessions except the current one
    pub async fn revoke_other_sessions(
        &self,
        user_id: Uuid,
        current_session_id: Uuid,
    ) -> Result<u64, ApiError> {
        let result = sqlx::query(
            r#"
            UPDATE sessions
            SET revoked_at = NOW()
            WHERE user_id = $1 AND id != $2 AND revoked_at IS NULL
            "#,
        )
        .bind(user_id)
        .bind(current_session_id)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// Check if a session is active (used in auth middleware)
    pub async fn is_session_active(
        &self,
        access_token_jti: Uuid,
    ) -> Result<bool, ApiError> {
        let count: (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(*)
            FROM sessions
            WHERE access_token_jti = $1
              AND revoked_at IS NULL
              AND expires_at > NOW()
            "#,
        )
        .bind(access_token_jti)
        .fetch_one(&self.pool)
        .await?;

        Ok(count.0 > 0)
    }

    /// Update last_used_at timestamp
    pub async fn touch_session(
        &self,
        access_token_jti: Uuid,
    ) -> Result<(), ApiError> {
        sqlx::query(
            r#"
            UPDATE sessions
            SET last_used_at = NOW()
            WHERE access_token_jti = $1
            "#,
        )
        .bind(access_token_jti)
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}
```

#### 3. API Routes (`backend/crates/api/src/routes/sessions.rs`)

```rust
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use uuid::Uuid;
use crate::auth::Claims;
use crate::services::session_service::SessionService;
use crate::error::ApiError;

/// GET /v1/sessions - List all active sessions for the authenticated user
pub async fn list_sessions(
    State(session_service): State<SessionService>,
    claims: Claims, // From auth middleware
) -> Result<impl IntoResponse, ApiError> {
    let sessions = session_service.list_user_sessions(claims.sub).await?;
    Ok(Json(sessions))
}

/// DELETE /v1/sessions/{id} - Revoke a specific session
pub async fn revoke_session(
    State(session_service): State<SessionService>,
    Path(session_id): Path<Uuid>,
    claims: Claims,
) -> Result<impl IntoResponse, ApiError> {
    session_service.revoke_session(session_id, claims.sub).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /v1/sessions - Revoke all sessions except current
pub async fn revoke_all_other_sessions(
    State(session_service): State<SessionService>,
    claims: Claims,
) -> Result<impl IntoResponse, ApiError> {
    let revoked_count = session_service
        .revoke_other_sessions(claims.sub, claims.session_id)
        .await?;
    
    Ok(Json(serde_json::json!({
        "revoked_count": revoked_count
    })))
}
```

#### 4. Update Auth Middleware

Add session validation to the auth middleware:

```rust
// In backend/crates/api/src/middleware/auth.rs

// After validating JWT, check if session is still active
let is_active = session_service.is_session_active(claims.jti).await?;
if !is_active {
    return Err(ApiError::Unauthorized("Session has been revoked"));
}

// Touch session to update last_used_at
session_service.touch_session(claims.jti).await.ok();
```

### Frontend Implementation

#### Session Management UI (`app/(app)/settings/page.tsx`)

Add a "Sessions" section in settings:

```typescript
import { useEffect, useState } from "react"
import { Monitor, Smartphone, X } from "lucide-react"

interface Session {
  id: string
  device_label: string | null
  ip_country: string | null
  created_at: string
  last_used_at: string
  is_current: boolean
}

export function SessionsSection() {
  const [sessions, setSessions] = useState<Session[]>([])
  const [isLoading, setIsLoading] = useState(true)

  useEffect(() => {
    // Fetch sessions from API
    fetch("/api/v1/sessions", {
      headers: {
        Authorization: `Bearer ${localStorage.getItem("engipay-token")}`,
      },
    })
      .then((res) => res.json())
      .then(setSessions)
      .finally(() => setIsLoading(false))
  }, [])

  const revokeSession = async (sessionId: string) => {
    await fetch(`/api/v1/sessions/${sessionId}`, {
      method: "DELETE",
      headers: {
        Authorization: `Bearer ${localStorage.getItem("engipay-token")}`,
      },
    })
    setSessions((prev) => prev.filter((s) => s.id !== sessionId))
  }

  const revokeAllOthers = async () => {
    await fetch("/api/v1/sessions", {
      method: "DELETE",
      headers: {
        Authorization: `Bearer ${localStorage.getItem("engipay-token")}`,
      },
    })
    setSessions((prev) => prev.filter((s) => s.is_current))
  }

  return (
    <section>
      <h2>Active Sessions</h2>
      <p>Manage devices that are signed in to your account</p>

      <button onClick={revokeAllOthers}>Sign out everywhere else</button>

      <ul>
        {sessions.map((session) => (
          <li key={session.id}>
            <div>
              {session.device_label || "Unknown Device"}
              {session.is_current && <span>(Current)</span>}
            </div>
            <div>
              Last active: {new Date(session.last_used_at).toLocaleString()}
            </div>
            {!session.is_current && (
              <button onClick={() => revokeSession(session.id)}>
                Sign out
              </button>
            )}
          </li>
        ))}
      </ul>
    </section>
  )
}
```

### Tests

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_revoked_session_fails_auth() {
        // Create session
        // Revoke it
        // Try to use the token
        // Assert it fails with 401
    }

    #[tokio::test]
    async fn test_revoke_all_other_sessions() {
        // Create 3 sessions for user
        // Revoke all except current
        // Assert only 1 session remains active
    }
}
```

---

## Issue #874: Rotating Refresh Tokens

### Implementation Overview

1. **Short-lived access tokens** (15 minutes)
2. **Long-lived refresh tokens** (30 days)
3. **Refresh token rotation** on each use
4. **Automatic refresh** in web client on 401

### Backend Changes

#### Update JWT Configuration

```rust
// backend/crates/api/src/auth/jwt.rs

pub const ACCESS_TOKEN_EXPIRY_MINS: i64 = 15;
pub const REFRESH_TOKEN_EXPIRY_DAYS: i64 = 30;

#[derive(Debug, Serialize, Deserialize)]
pub struct RefreshTokenClaims {
    pub sub: Uuid,       // user_id
    pub jti: Uuid,       // unique refresh token ID
    pub exp: i64,        // expiration timestamp
    pub session_id: Uuid, // links to sessions table
}
```

#### Add Refresh Endpoint

```rust
// POST /v1/auth/refresh

pub async fn refresh_token(
    State(state): State<AppState>,
    Json(body): Json<RefreshTokenRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    // 1. Validate refresh token
    let claims = validate_refresh_token(&body.refresh_token)?;
    
    // 2. Check if refresh token is still valid in database
    let session = state.session_service
        .get_session_by_refresh_jti(claims.jti)
        .await?;
    
    if session.revoked_at.is_some() {
        // Refresh token reuse detected! Revoke entire session family
        state.session_service
            .revoke_session_family(session.id)
            .await?;
        return Err(ApiError::Unauthorized("Refresh token reuse detected"));
    }
    
    // 3. Issue new access + refresh tokens
    let new_access_jti = Uuid::new_v4();
    let new_refresh_jti = Uuid::new_v4();
    
    let new_access_token = create_access_token(claims.sub, new_access_jti, session.id)?;
    let new_refresh_token = create_refresh_token(claims.sub, new_refresh_jti, session.id)?;
    
    // 4. Update session with new token JTIs
    state.session_service
        .rotate_session_tokens(session.id, new_access_jti, new_refresh_jti)
        .await?;
    
    Ok(Json(AuthResponse {
        access_token: new_access_token,
        refresh_token: new_refresh_token,
        expires_in: ACCESS_TOKEN_EXPIRY_MINS * 60,
    }))
}
```

### Frontend Changes

#### API Client with Auto-Refresh

```typescript
// lib/api-client.ts

let isRefreshing = false
let refreshPromise: Promise<string> | null = null

async function refreshAccessToken(): Promise<string> {
  if (isRefreshing && refreshPromise) {
    return refreshPromise
  }

  isRefreshing = true
  refreshPromise = (async () => {
    const refreshToken = localStorage.getItem("engipay-refresh-token")
    if (!refreshToken) throw new Error("No refresh token")

    const response = await fetch("/api/v1/auth/refresh", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ refresh_token: refreshToken }),
    })

    if (!response.ok) {
      // Refresh failed, sign out
      localStorage.removeItem("engipay-token")
      localStorage.removeItem("engipay-refresh-token")
      window.location.href = "/sign-in"
      throw new Error("Refresh failed")
    }

    const data = await response.json()
    localStorage.setItem("engipay-token", data.access_token)
    localStorage.setItem("engipay-refresh-token", data.refresh_token)
    return data.access_token
  })()

  try {
    return await refreshPromise
  } finally {
    isRefreshing = false
    refreshPromise = null
  }
}

export async function apiRequest(url: string, options: RequestInit = {}) {
  const token = localStorage.getItem("engipay-token")
  
  const response = await fetch(url, {
    ...options,
    headers: {
      ...options.headers,
      Authorization: `Bearer ${token}`,
    },
  })

  // Auto-refresh on 401
  if (response.status === 401) {
    try {
      const newToken = await refreshAccessToken()
      // Retry original request with new token
      return fetch(url, {
        ...options,
        headers: {
          ...options.headers,
          Authorization: `Bearer ${newToken}`,
        },
      })
    } catch {
      // Refresh failed, let caller handle
      return response
    }
  }

  return response
}
```

---

## Issue #875: Trusted Withdrawal Addresses

### Implementation Overview

1. Users can mark addresses as "trusted"
2. New trusted addresses enter cooling-off period
3. After cooling-off expires, withdrawals to that address skip the wait
4. Alert sent when trusted address is added

### Database Migration

```sql
-- backend/migrations/0021_trusted_addresses.sql

CREATE TABLE IF NOT EXISTS trusted_withdrawal_addresses (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  
  chain TEXT NOT NULL, -- 'stellar', 'base', 'bitcoin'
  address TEXT NOT NULL,
  label TEXT, -- user-friendly name
  
  added_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  active_at TIMESTAMPTZ NOT NULL, -- added_at + cooling_off_period
  revoked_at TIMESTAMPTZ,
  
  UNIQUE(user_id, chain, address)
);

CREATE INDEX trusted_addresses_user_id_idx ON trusted_withdrawal_addresses(user_id);
CREATE INDEX trusted_addresses_active_idx ON trusted_withdrawal_addresses(user_id, active_at) 
  WHERE revoked_at IS NULL;
```

### Backend Service

```rust
impl TrustedAddressService {
    pub async fn add_trusted_address(
        &self,
        user_id: Uuid,
        chain: &str,
        address: &str,
        label: Option<String>,
    ) -> Result<TrustedAddress, ApiError> {
        let cooling_off_hours = self.config.cooling_off_hours;
        let active_at = Utc::now() + Duration::hours(cooling_off_hours);
        
        let trusted = sqlx::query_as::<_, TrustedAddress>(
            r#"
            INSERT INTO trusted_withdrawal_addresses (user_id, chain, address, label, active_at)
            VALUES ($1, $2, $3, $4, $5)
            RETURNING *
            "#,
        )
        .bind(user_id)
        .bind(chain)
        .bind(address)
        .bind(label)
        .bind(active_at)
        .fetch_one(&self.pool)
        .await?;
        
        // Send alert email/notification
        self.alert_service.send_trusted_address_alert(user_id, &trusted).await?;
        
        Ok(trusted)
    }
    
    pub async fn is_address_trusted(
        &self,
        user_id: Uuid,
        chain: &str,
        address: &str,
    ) -> Result<bool, ApiError> {
        let count: (i64,) = sqlx::query_as(
            r#"
            SELECT COUNT(*)
            FROM trusted_withdrawal_addresses
            WHERE user_id = $1
              AND chain = $2
              AND address = $3
              AND active_at <= NOW()
              AND revoked_at IS NULL
            "#,
        )
        .bind(user_id)
        .bind(chain)
        .bind(address)
        .fetch_one(&self.pool)
        .await?;
        
        Ok(count.0 > 0)
    }
}
```

### Integration with Withdrawal Service

```rust
// In backend/crates/api/src/services/cooling_off.rs

pub async fn process_withdrawal(
    &self,
    user_id: Uuid,
    withdrawal: &Withdrawal,
) -> Result<WithdrawalDecision, ApiError> {
    // Check if address is trusted
    let is_trusted = self.trusted_address_service
        .is_address_trusted(user_id, &withdrawal.chain, &withdrawal.destination)
        .await?;
    
    if is_trusted {
        // Skip cooling-off for trusted addresses
        return Ok(WithdrawalDecision::Approved);
    }
    
    // Apply normal cooling-off logic
    self.apply_cooling_off(withdrawal).await
}
```

### Frontend UI

```typescript
// app/(app)/settings/page.tsx - Trusted Addresses Section

export function TrustedAddressesSection() {
  const [addresses, setAddresses] = useState([])
  
  const addAddress = async (chain: string, address: string, label: string) => {
    const response = await apiRequest("/api/v1/trusted-addresses", {
      method: "POST",
      body: JSON.stringify({ chain, address, label }),
    })
    
    const newAddress = await response.json()
    setAddresses([...addresses, newAddress])
  }
  
  return (
    <section>
      <h2>Trusted Withdrawal Addresses</h2>
      <p>Withdrawals to trusted addresses skip the cooling-off period</p>
      
      <button onClick={() => setShowAddDialog(true)}>
        Add Trusted Address
      </button>
      
      <ul>
        {addresses.map((addr) => (
          <li key={addr.id}>
            <div>{addr.label || addr.address}</div>
            {addr.active_at > new Date() && (
              <span>Becomes active in {/* time remaining */}</span>
            )}
          </li>
        ))}
      </ul>
    </section>
  )
}
```

---

## Testing Requirements

All implementations must include:

1. **Unit tests** for service logic
2. **Integration tests** for API endpoints
3. **Database tests** for migration and constraints
4. **E2E tests** for critical user flows

## Checklist Before PR

- [ ] All migrations run cleanly
- [ ] Cargo clippy passes with zero warnings
- [ ] All tests pass
- [ ] Manual testing on testnet
- [ ] Documentation updated
- [ ] DEVELOPMENT.md checks pass
