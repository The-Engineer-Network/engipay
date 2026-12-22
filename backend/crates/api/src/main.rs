use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use engipay_api::middleware::rate_limit::RateLimiter;
use engipay_api::notifications::{
    EmailSender, FakeEmailSender, NotificationDispatcher, PostgresNotificationStore,
    SmtpEmailSender,
};
use engipay_api::services::destination_screen::StaticBlockList;
use engipay_api::services::price_source::FiatRateSource;
use engipay_api::{AppState, config::Config, router};
use sqlx::postgres::PgPoolOptions;
use tracing::{info, warn};

#[derive(Debug)]
enum Command {
    Serve,
    Freeze {
        user_id: uuid::Uuid,
        reason: String,
    },
    Unfreeze {
        user_id: uuid::Uuid,
    },
    ReviewList,
    ReviewApprove {
        withdrawal_id: uuid::Uuid,
    },
    ReviewReject {
        withdrawal_id: uuid::Uuid,
        reason: String,
    },
}

fn parse_args() -> anyhow::Result<Command> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("freeze") => {
            let user_id_str = args
                .next()
                .context("freeze requires <user-id> argument")?;
            let user_id = uuid::Uuid::parse_str(&user_id_str)
                .context("user-id must be a valid UUID")?;
            
            // Look for --reason flag
            let mut reason = None;
            while let Some(arg) = args.next() {
                if arg == "--reason" {
                    reason = Some(args.next().context("--reason requires a value")?);
                    break;
                }
            }
            let reason = reason.context("freeze requires --reason <text>")?;
            
            Ok(Command::Freeze { user_id, reason })
        }
        Some("unfreeze") => {
            let user_id_str = args
                .next()
                .context("unfreeze requires <user-id> argument")?;
            let user_id = uuid::Uuid::parse_str(&user_id_str)
                .context("user-id must be a valid UUID")?;
            Ok(Command::Unfreeze { user_id })
        }
        Some("review") => {
            let sub = args
                .next()
                .context("review requires a subcommand: list, approve, or reject")?;
            match sub.as_str() {
                "list" => Ok(Command::ReviewList),
                "approve" => {
                    let id_str = args
                        .next()
                        .context("review approve requires <withdrawal-id> argument")?;
                    let withdrawal_id = uuid::Uuid::parse_str(&id_str)
                        .context("withdrawal-id must be a valid UUID")?;
                    Ok(Command::ReviewApprove { withdrawal_id })
                }
                "reject" => {
                    let id_str = args
                        .next()
                        .context("review reject requires <withdrawal-id> argument")?;
                    let withdrawal_id = uuid::Uuid::parse_str(&id_str)
                        .context("withdrawal-id must be a valid UUID")?;
                    let mut reason = None;
                    while let Some(arg) = args.next() {
                        if arg == "--reason" {
                            reason = Some(args.next().context("--reason requires a value")?);
                            break;
                        }
                    }
                    let reason = reason.context("review reject requires --reason <text>")?;
                    Ok(Command::ReviewReject {
                        withdrawal_id,
                        reason,
                    })
                }
                other => anyhow::bail!("unknown review subcommand: {other}"),
            }
        }
        Some(other) => anyhow::bail!("unknown command: {other}"),
        None => Ok(Command::Serve),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::from_env().context("invalid configuration")?;
    init_tracing(&config);

    let command = parse_args()?;

    match command {
        Command::Serve => run_server(config).await,
        Command::Freeze { user_id, reason } => freeze_account(user_id, reason).await,
        Command::Unfreeze { user_id } => unfreeze_account(user_id).await,
        Command::ReviewList => review_list().await,
        Command::ReviewApprove { withdrawal_id } => review_approve(withdrawal_id).await,
        Command::ReviewReject {
            withdrawal_id,
            reason,
        } => review_reject(withdrawal_id, reason).await,
    }
}

async fn freeze_account(user_id: uuid::Uuid, reason: String) -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL")
        .context("DATABASE_URL must be set for freeze command")?;
    let pool = sqlx::PgPool::connect(&database_url).await?;
    
    let actor = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string());

    // Check if user exists
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = $1)")
        .bind(user_id)
        .fetch_one(&pool)
        .await?;
    
    if !exists {
        anyhow::bail!("user {user_id} does not exist");
    }

    // Freeze the account
    sqlx::query(
        "UPDATE user_profiles 
         SET frozen = true, frozen_reason = $2, frozen_by = NULL 
         WHERE user_id = $1"
    )
    .bind(user_id)
    .bind(&reason)
    .execute(&pool)
    .await?;

    // Record in audit log
    sqlx::query(
        "INSERT INTO freeze_audit (user_id, action, reason, actor) 
         VALUES ($1, 'freeze', $2, $3)"
    )
    .bind(user_id)
    .bind(&reason)
    .bind(&actor)
    .execute(&pool)
    .await?;

    info!(user_id = %user_id, actor = %actor, reason = %reason, "account frozen");
    println!("Account {user_id} frozen by {actor}: {reason}");
    Ok(())
}

async fn unfreeze_account(user_id: uuid::Uuid) -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL")
        .context("DATABASE_URL must be set for unfreeze command")?;
    let pool = sqlx::PgPool::connect(&database_url).await?;
    
    let actor = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string());

    // Check if user exists
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = $1)")
        .bind(user_id)
        .fetch_one(&pool)
        .await?;
    
    if !exists {
        anyhow::bail!("user {user_id} does not exist");
    }

    // Unfreeze the account
    sqlx::query(
        "UPDATE user_profiles 
         SET frozen = false, frozen_reason = NULL, frozen_by = NULL 
         WHERE user_id = $1"
    )
    .bind(user_id)
    .execute(&pool)
    .await?;

    // Record in audit log
    sqlx::query(
        "INSERT INTO freeze_audit (user_id, action, reason, actor) 
         VALUES ($1, 'unfreeze', NULL, $2)"
    )
    .bind(user_id)
    .bind(&actor)
    .execute(&pool)
    .await?;

    info!(user_id = %user_id, actor = %actor, "account unfrozen");
    println!("Account {user_id} unfrozen by {actor}");
    Ok(())
}

fn operator_identity() -> String {
    std::env::var("OPERATOR_ID")
        .or_else(|_| std::env::var("USER"))
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

async fn review_list() -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL")
        .context("DATABASE_URL must be set for review command")?;
    let pool = sqlx::PgPool::connect(&database_url).await?;

    let rows: Vec<(uuid::Uuid, uuid::Uuid, i64, String)> = sqlx::query_as(
        "SELECT id, user_id, amount_minor, status FROM withdrawals \
         WHERE status = 'pending_manual_review' ORDER BY created_at ASC",
    )
    .fetch_all(&pool)
    .await?;

    if rows.is_empty() {
        println!("No withdrawals pending manual review.");
        return Ok(());
    }

    for (id, user_id, amount_minor, status) in rows {
        println!("{id} user={user_id} amount_minor={amount_minor} status={status}");
    }
    Ok(())
}

async fn review_approve(withdrawal_id: uuid::Uuid) -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL")
        .context("DATABASE_URL must be set for review command")?;
    let pool = sqlx::PgPool::connect(&database_url).await?;
    let actor = operator_identity();

    let mut tx = pool.begin().await?;

    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM withdrawals WHERE id = $1 FOR UPDATE")
            .bind(withdrawal_id)
            .fetch_optional(&mut *tx)
            .await?;

    let status = status.context(format!("withdrawal {withdrawal_id} does not exist"))?;
    if status != "pending_manual_review" {
        anyhow::bail!(
            "withdrawal {withdrawal_id} is not pending manual review (status: {status})"
        );
    }

    let prior_approvals: Vec<String> = sqlx::query_scalar(
        "SELECT actor FROM withdrawal_review_audit \
         WHERE withdrawal_id = $1 AND action = 'approve'",
    )
    .bind(withdrawal_id)
    .fetch_all(&mut *tx)
    .await?;

    if prior_approvals.iter().any(|a| a == &actor) {
        anyhow::bail!("operator {actor} has already approved withdrawal {withdrawal_id}");
    }

    sqlx::query(
        "INSERT INTO withdrawal_review_audit (withdrawal_id, action, reason, actor) \
         VALUES ($1, 'approve', NULL, $2)",
    )
    .bind(withdrawal_id)
    .bind(&actor)
    .execute(&mut *tx)
    .await?;

    let distinct_approvers = prior_approvals.len() + 1;
    if distinct_approvers >= 2 {
        sqlx::query("UPDATE withdrawals SET status = 'pending_signing' WHERE id = $1")
            .bind(withdrawal_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        info!(withdrawal_id = %withdrawal_id, actor = %actor, "withdrawal approved and released to signing");
        println!("Withdrawal {withdrawal_id} approved by {actor}; released to signing.");
    } else {
        tx.commit().await?;
        info!(withdrawal_id = %withdrawal_id, actor = %actor, "withdrawal approval recorded; awaiting second operator");
        println!(
            "Withdrawal {withdrawal_id} approved by {actor}; awaiting a second distinct operator."
        );
    }
    Ok(())
}

async fn review_reject(withdrawal_id: uuid::Uuid, reason: String) -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL")
        .context("DATABASE_URL must be set for review command")?;
    let pool = sqlx::PgPool::connect(&database_url).await?;
    let actor = operator_identity();

    let mut tx = pool.begin().await?;

    let row: Option<(String, uuid::Uuid, i64)> = sqlx::query_as(
        "SELECT status, user_id, amount_minor FROM withdrawals WHERE id = $1 FOR UPDATE",
    )
    .bind(withdrawal_id)
    .fetch_optional(&mut *tx)
    .await?;

    let (status, user_id, amount_minor) =
        row.context(format!("withdrawal {withdrawal_id} does not exist"))?;
    if status != "pending_manual_review" {
        anyhow::bail!(
            "withdrawal {withdrawal_id} is not pending manual review (status: {status})"
        );
    }

    sqlx::query("UPDATE withdrawals SET status = 'rejected' WHERE id = $1")
        .bind(withdrawal_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("UPDATE balances SET available_minor = available_minor + $2 WHERE user_id = $1")
        .bind(user_id)
        .bind(amount_minor)
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "INSERT INTO withdrawal_review_audit (withdrawal_id, action, reason, actor) \
         VALUES ($1, 'reject', $2, $3)",
    )
    .bind(withdrawal_id)
    .bind(&reason)
    .bind(&actor)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    info!(withdrawal_id = %withdrawal_id, actor = %actor, reason = %reason, "withdrawal rejected and balance restored");
    println!("Withdrawal {withdrawal_id} rejected by {actor}: {reason}");
    Ok(())
}

async fn run_server(config: Config) -> anyhow::Result<()> {
    let database = match &config.database_url {
        Some(url) => {
            let pool = PgPoolOptions::new()
                .max_connections(config.db_max_connections)
                .acquire_timeout(std::time::Duration::from_secs(5))
                .connect(url)
                .await
                .context("could not connect to Postgres")?;
            sqlx::migrate!("../../migrations")
                .run(&pool)
                .await
                .context("database migrations failed")?;
            info!("database connected and migrations applied");
            Some(pool)
        }
        None => {
            warn!("DATABASE_URL is not set; running without a database");
            None
        }
    };

    let replica_database = match std::env::var("REPLICA_DATABASE_URL") {
        Ok(url) if !url.is_empty() => {
            let pool = PgPoolOptions::new()
                .max_connections(config.db_max_connections)
                .acquire_timeout(std::time::Duration::from_secs(5))
                .connect(&url)
                .await
                .context("could not connect to replica Postgres")?;
            info!("replica database connected");
            Some(pool)
        }
        _ => {
            warn!("REPLICA_DATABASE_URL is not set; balance reads will use the primary database");
            None
        }
    };

    let mut state = AppState::with_fakes(database, config.clone(), RateLimiter::new());
    state.replica_database = replica_database;

    if config.production_mode {
        state.fiat_rate_source = Arc::new(FiatRateSource::http_default(
            std::time::Duration::from_secs(config.fiat_rate_max_age_seconds),
            config.fiat_rate_max_deviation_bps,
        )?);
        state
            .fake_provider_names
            .retain(|name| *name != "fiat_rate_source (FakeFiatRateSource)");
    }

    if config.production_mode && !state.fake_provider_names.is_empty() {
        let fakes = state.fake_provider_names.join(", ");
        anyhow::bail!(
            "refusing to start in production mode with fake providers: {fakes}. \
             Configure real provider credentials or unset ENGIPAY_ENV=production."
        );
    }

    if let Some(database) = state.database.clone() {
        let email_sender: Arc<dyn EmailSender> = match SmtpEmailSender::from_env()? {
            Some(sender) => Arc::new(sender),
            None if config.production_mode => {
                anyhow::bail!("SMTP_HOST and SMTP_FROM must be configured in production")
            }
            None => Arc::new(FakeEmailSender::default()),
        };
        let dispatcher =
            NotificationDispatcher::new(PostgresNotificationStore::new(database), email_sender);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
            loop {
                ticker.tick().a

/* … truncated 2309 chars — edit only what you need near the top … */
