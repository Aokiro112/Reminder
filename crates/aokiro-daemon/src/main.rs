//! Localhost reminder scheduler daemon and HTTP API.

mod mailer;

use aokiro_core::config::AppConfig;
use aokiro_core::db::ReminderStore;
use aokiro_core::models::{CreateReminderRequest, Reminder};
use anyhow::{Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use mailer::SmtpMailer;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::time::Duration;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Clone)]
struct AppState {
    store: ReminderStore,
    mailer: SmtpMailer,
    smtp_configured: bool,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    pending_count: usize,
    smtp_configured: bool,
}

#[derive(Deserialize)]
struct ListQuery {
    all: Option<bool>,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = AppConfig::load()?;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let store = ReminderStore::open(&cfg.database_path)?;
    let mailer = SmtpMailer::new(cfg.clone());

    let scheduler_store = store.clone();
    let scheduler_mailer = mailer.clone();
    let scheduler_cfg = cfg.clone();
    tokio::spawn(async move {
        run_scheduler(scheduler_store, scheduler_mailer, scheduler_cfg).await;
    });

    let state = AppState {
        store,
        mailer,
        smtp_configured: cfg.has_smtp_config(),
    };

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/reminders", get(list_reminders_handler).post(create_reminder_handler))
        .route("/reminders/{id}", delete(cancel_reminder_handler))
        .route("/reminders/test-email", post(test_email_handler))
        .with_state(state);

    let addr: SocketAddr = format!("{}:{}", cfg.daemon_host, cfg.daemon_port)
        .parse()
        .context("invalid daemon bind address")?;
    info!(%addr, db = %cfg.database_path.display(), "aokiro-daemon listening");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn run_scheduler(store: ReminderStore, mailer: SmtpMailer, cfg: AppConfig) {
    let poll = Duration::from_millis(cfg.scheduler_poll_ms.max(250));
    loop {
        let now = Utc::now();
        match store.claim_due_reminders(now, cfg.missed_grace_secs) {
            Ok(due) => {
                for reminder in due {
                    info!(id = %reminder.id, title = %reminder.title, "sending reminder email");
                    match mailer.send_reminder(&reminder).await {
                        Ok(()) => {
                            if let Err(err) = store.mark_sent(&reminder.id, Utc::now()) {
                                error!(id = %reminder.id, %err, "failed to mark reminder sent");
                            }
                        }
                        Err(err) => {
                            warn!(id = %reminder.id, %err, "reminder email attempt failed");
                            let _ = store.record_failure(
                                &reminder.id,
                                &err.to_string(),
                                cfg.email_max_attempts,
                                cfg.email_retry_base_secs,
                                Utc::now(),
                            );
                        }
                    }
                }
            }
            Err(err) => error!(%err, "scheduler poll error"),
        }
        tokio::time::sleep(poll).await;
    }
}

async fn health_handler(State(state): State<AppState>) -> Result<Json<HealthResponse>, (StatusCode, Json<ErrorResponse>)> {
    let pending = state
        .store
        .list_reminders(false)
        .map_err(internal_err)?
        .len();
    Ok(Json(HealthResponse {
        status: "ok",
        pending_count: pending,
        smtp_configured: state.smtp_configured,
    }))
}

async fn list_reminders_handler(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<Reminder>>, (StatusCode, Json<ErrorResponse>)> {
    let items = state
        .store
        .list_reminders(query.all.unwrap_or(false))
        .map_err(internal_err)?;
    Ok(Json(items))
}

async fn create_reminder_handler(
    State(state): State<AppState>,
    Json(req): Json<CreateReminderRequest>,
) -> Result<(StatusCode, Json<Reminder>), (StatusCode, Json<ErrorResponse>)> {
    let created = state.store.create_reminder(req).map_err(internal_err)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn cancel_reminder_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    let removed = state.store.cancel_reminder(&id).map_err(internal_err)?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: "pending reminder not found".to_string(),
            }),
        ))
    }
}

async fn test_email_handler(
    State(state): State<AppState>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    state.mailer.send_test_email().await.map_err(internal_err)?;
    Ok(StatusCode::OK)
}

fn internal_err(err: anyhow::Error) -> (StatusCode, Json<ErrorResponse>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse {
            error: err.to_string(),
        }),
    )
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    info!("shutdown signal received");
}
