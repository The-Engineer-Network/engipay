use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::{Context, bail};
use engipay_core::{Asset, Money, UserId};
use engipay_ledger::outbox::DomainEvent;
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use serde_json::Value as JsonValue;
use sqlx::{PgPool, Row};
use uuid::Uuid;

pub type SendFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailMessage {
    pub to: String,
    pub subject: String,
    pub body: String,
}

pub trait EmailSender: Send + Sync {
    fn send<'a>(&'a self, email: &'a EmailMessage) -> SendFuture<'a>;
}

pub struct SmtpEmailSender {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

impl SmtpEmailSender {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let host = non_empty_env("SMTP_HOST");
        let from = non_empty_env("SMTP_FROM");
        let username = non_empty_env("SMTP_USERNAME");
        let password = non_empty_env("SMTP_PASSWORD");
        let port = non_empty_env("SMTP_PORT");

        if host.is_none()
            && from.is_none()
            && username.is_none()
            && password.is_none()
            && port.is_none()
        {
            return Ok(None);
        }

        let host = host.context("SMTP_HOST is required when SMTP settings are provided")?;
        let from = from.context("SMTP_FROM is required when SMTP settings are provided")?;
        let port = match port {
            Some(value) => value
                .parse::<u16>()
                .context("SMTP_PORT must be a valid port number")?,
            None => 587,
        };
        let from = from
            .parse::<Mailbox>()
            .context("SMTP_FROM must be a valid email address")?;

        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::relay(&host)
            .with_context(|| format!("invalid SMTP relay host {host:?}"))?
            .port(port);
        match (username, password) {
            (Some(username), Some(password)) => {
                builder = builder.credentials(Credentials::new(username, password));
            }
            (None, None) => {}
            _ => bail!("SMTP_USERNAME and SMTP_PASSWORD must be configured together"),
        }

        Ok(Some(Self {
            transport: builder.build(),
            from,
        }))
    }
}

impl EmailSender for SmtpEmailSender {
    fn send<'a>(&'a self, email: &'a EmailMessage) -> SendFuture<'a> {
        Box::pin(async move {
            let to = email
                .to
                .parse::<Mailbox>()
                .context("recipient email address is invalid")?;
            let message = Message::builder()
                .from(self.from.clone())
                .to(to)
                .subject(&email.subject)
                .body(email.body.clone())
                .context("could not construct notification email")?;
            self.transport
                .send(message)
                .await
                .context("SMTP provider rejected notification email")?;
            Ok(())
        })
    }
}

#[derive(Default)]
pub struct FakeEmailSender {
    sent: Mutex<Vec<EmailMessage>>,
}

impl FakeEmailSender {
    pub fn sent_messages(&self) -> anyhow::Result<Vec<EmailMessage>> {
        self.sent
            .lock()
            .map(|messages| messages.clone())
            .map_err(|error| anyhow::anyhow!("fake email sender lock poisoned: {error}"))
    }
}

impl EmailSender for FakeEmailSender {
    fn send<'a>(&'a self, email: &'a EmailMessage) -> SendFuture<'a> {
        Box::pin(async move {
            self.sent
                .lock()
                .map_err(|error| anyhow::anyhow!("fake email sender lock poisoned: {error}"))?
                .push(email.clone());
            tracing::info!(to = %email.to, subject = %email.subject, "fake notification email sent");
            Ok(())
        })
    }
}

#[derive(Debug, Clone)]
pub struct PendingNotification {
    pub id: Uuid,
    pub event_type: String,
    pub payload: JsonValue,
}

#[derive(Debug, Clone)]
pub struct EmailRecipient {
    pub address: Option<String>,
    pub enabled: bool,
}

pub trait NotificationStore: Send + Sync {
    fn fetch_pending(
        &self,
        limit: i64,
    ) -> impl Future<Output = anyhow::Result<Vec<PendingNotification>>> + Send;

    fn claim(&self, event_id: Uuid) -> impl Future<Output = anyhow::Result<bool>> + Send;

    fn recipient(
        &self,
        user_id: UserId,
    ) -> impl Future<Output = anyhow::Result<Option<EmailRecipient>>> + Send;
}

pub struct PostgresNotificationStore {
    pool: PgPool,
}

impl PostgresNotificationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl NotificationStore for PostgresNotificationStore {
    async fn fetch_pending(&self, limit: i64) -> anyhow::Result<Vec<PendingNotification>> {
        let rows = sqlx::query(
            "SELECT id, event_type, payload \
             FROM outbox_events e \
             WHERE e.event_type IN ('funds_deposited', 'withdrawal_settled', 'withdrawal_failed') \
               AND NOT EXISTS ( \
                   SELECT 1 FROM outbox_consumed c \
                   WHERE c.consumer_name = 'email-notifications' AND c.event_id = e.id \
               ) \
             ORDER BY e.sequence ASC \
             LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("failed to fetch pending email notifications")?;

        Ok(rows
            .into_iter()
            .map(|row| PendingNotification {
                id: row.get("id"),
                event_type: row.get("event_type"),
                payload: row.get("payload"),
            })
            .collect())
    }

    async fn claim(&self, event_id: Uuid) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "INSERT INTO outbox_consumed (consumer_name, event_id) \
             VALUES ('email-notifications', $1) \
             ON CONFLICT DO NOTHING",
        )
        .bind(event_id)
        .execute(&self.pool)
        .await
        .context("failed to claim email notification event")?;
        Ok(result.rows_affected() == 1)
    }

    async fn recipient(&self, user_id: UserId) -> anyhow::Result<Option<EmailRecipient>> {
        let row = sqlx::query(
            "SELECT email, email_notifications_enabled \
             FROM user_profiles WHERE id = $1",
        )
        .bind(user_id.as_uuid())
        .fetch_optional(&self.pool)
        .await
        .context("failed to load notification email preference")?;

        Ok(row.map(|row| EmailRecipient {
            address: row.get("email"),
            enabled: row.get("email_notifications_enabled"),
        }))
    }
}

pub struct NotificationDispatcher<S> {
    store: S,
    sender: Arc<dyn EmailSender>,
}

impl<S: NotificationStore> NotificationDispatcher<S> {
    pub fn new(store: S, sender: Arc<dyn EmailSender>) -> Self {
        Self { store, sender }
    }

    pub async fn run_once(&self) -> anyhow::Result<usize> {
        let events = self.store.fetch_pending(100).await?;
        let mut sent = 0usize;

        for event in events {
            let domain_event: DomainEvent = serde_json::from_value(event.payload)
                .with_context(|| format!("invalid {} event payload", event.event_type))?;
            if domain_event.event_type() != event.event_type {
                bail!("outbox event type does not match its payload");
            }
            let (user_id, subject, body) = render_email(domain_event)
                .with_context(|| format!("unsupported notification event {}", event.event_type))?;

            if !self.store.claim(event.id).await? {
                continue;
            }

            let Some(recipient) = self.store.recipient(user_id).await? else {
                tracing::warn!(%user_id, "email notification skipped: user profile not found");
                continue;
            };
            if !recipient.enabled {
                continue;
            }
            let Some(address) = recipient
                .address
                .filter(|address| !address.trim().is_empty())
            else {
                tracing::warn!(%user_id, "email notification skipped: user has no email address");
                continue;
            };

            let message = EmailMessage {
                to: address,
                subject,
                body,
            };
            self.sender.send(&message).await.with_context(|| {
                format!(
                    "failed to send {} email for event {}",
                    event.event_type, event.id
                )
            })?;
            sent = sent.saturating_add(1);
        }

        Ok(sent)
    }
}

fn render_email(event: DomainEvent) -> anyhow::Result<(UserId, String, String)> {
    let (user_id, subject, body) = match event {
        DomainEvent::FundsDeposited {
            user_id,
            asset,
            amount,
            ..
        } => (
            user_id,
            format!("Your {asset} deposit has arrived"),
            format!(
                "Your deposit of {} has been credited to your EngiPay account.",
                Money::from_minor(asset, amount)
            ),
        ),
        DomainEvent::WithdrawalSettled {
            user_id,
            asset,
            amount,
            ..
        } => (
            user_id,
            "Your withdrawal is complete".to_owned(),
            format!(
                "Your withdrawal of {} has been sent.",
                Money::from_minor(asset, amount)
            ),
        ),
        DomainEvent::WithdrawalFailed {
            user_id,
            asset,
            amount,
            ..
        } => (
            user_id,
            "Your withdrawal could not be completed".to_owned(),
            format!(
                "Your withdrawal of {} could not be completed. The funds have been returned to your EngiPay balance.",
                Money::from_minor(asset, amount)
            ),
        ),
        _ => bail!("event is not an email notification event"),
    };
    Ok((user_id, subject, body))
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryStore {
        events: Mutex<Vec<PendingNotification>>,
        recipients: Mutex<HashMap<Uuid, EmailRecipient>>,
        claimed: Mutex<HashSet<Uuid>>,
    }

    impl NotificationStore for MemoryStore {
        async fn fetch_pending(&self, _limit: i64) -> anyhow::Result<Vec<PendingNotification>> {
            let claimed = self.claimed.lock().unwrap();
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| !claimed.contains(&event.id))
                .cloned()
                .collect())
        }

        async fn claim(&self, event_id: Uuid) -> anyhow::Result<bool> {
            Ok(self.claimed.lock().unwrap().insert(event_id))
        }

        async fn recipient(&self, user_id: UserId) -> anyhow::Result<Option<EmailRecipient>> {
            Ok(self
                .recipients
                .lock()
                .unwrap()
                .get(&user_id.as_uuid())
                .cloned())
        }
    }

    fn store_with_deposit(enabled: bool) -> (MemoryStore, UserId) {
        let user_id = UserId::new();
        let event = DomainEvent::FundsDeposited {
            user_id,
            asset: Asset::Usdc,
            amount: 25_000_000,
            reference: "deposit-test".to_owned(),
        };
        let store = MemoryStore::default();
        store.events.lock().unwrap().push(PendingNotification {
            id: Uuid::new_v4(),
            event_type: "funds_deposited".to_owned(),
            payload: serde_json::to_value(event).unwrap(),
        });
        store.recipients.lock().unwrap().insert(
            user_id.as_uuid(),
            EmailRecipient {
                address: Some("user@example.com".to_owned()),
                enabled,
            },
        );
        (store, user_id)
    }

    #[tokio::test]
    async fn credited_deposit_sends_one_email_even_when_event_is_retried() {
        let (store, _) = store_with_deposit(true);
        let sender = Arc::new(FakeEmailSender::default());
        let dispatcher = NotificationDispatcher::new(store, sender.clone());

        assert_eq!(dispatcher.run_once().await.unwrap(), 1);
        assert_eq!(dispatcher.run_once().await.unwrap(), 0);

        let messages = sender.sent_messages().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, "user@example.com");
        assert!(messages[0].body.contains("2.5 USDC"));
    }

    #[tokio::test]
    async fn disabled_email_preference_suppresses_the_notification() {
        let (store, _) = store_with_deposit(false);
        let sender = Arc::new(FakeEmailSender::default());
        let dispatcher = NotificationDispatcher::new(store, sender.clone());

        assert_eq!(dispatcher.run_once().await.unwrap(), 0);
        assert!(sender.sent_messages().unwrap().is_empty());
    }

    #[test]
    fn withdrawal_events_render_separate_status_templates() {
        let user_id = UserId::new();
        let settled = render_email(DomainEvent::WithdrawalSettled {
            user_id,
            asset: Asset::Usdc,
            amount: 10_000_000,
            reference: "withdrawal-settled".to_owned(),
        })
        .unwrap();
        let failed = render_email(DomainEvent::WithdrawalFailed {
            user_id,
            asset: Asset::Usdc,
            amount: 10_000_000,
            reference: "withdrawal-failed".to_owned(),
        })
        .unwrap();

        assert_eq!(settled.1, "Your withdrawal is complete");
        assert!(settled.2.contains("1 USDC"));
        assert_eq!(failed.1, "Your withdrawal could not be completed");
        assert!(failed.2.contains("returned to your EngiPay balance"));
    }
}
