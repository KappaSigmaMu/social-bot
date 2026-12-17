use anyhow::Result;
use element_bot::chain::{Society, SubxtKusama};
use element_bot::config::Config;
use element_bot::logging;
use element_bot::matrix::{CommandGate, MatrixClient};
use element_bot::notifications::Notifications;
use element_bot::ratelimit::SystemClock;
use element_bot::store::OverrideStore;
use std::sync::Arc;
use tokio::signal::unix::{SignalKind, signal};
use tracing::info;

/// Waits for a signal that stops the bot, so every exit leaves a log line.
async fn shutdown_signal() -> Result<&'static str> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    Ok(tokio::select! {
        _ = terminate.recv() => "SIGTERM",
        _ = interrupt.recv() => "SIGINT",
        _ = hangup.recv() => "SIGHUP",
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let _log_guard = logging::init("element-bot");

    let config = Config::from_env()?;
    let matrix = MatrixClient::new(
        &config.matrix_homeserver,
        config.matrix_token,
        config.matrix_user_id.clone(),
    )?;
    let room_id = matrix.resolve_room_id(&config.matrix_room).await?;

    if config.sample_mode {
        matrix
            .send_message(&room_id, "Sample message from element-bot", None)
            .await?;
        return Ok(());
    }

    let store = OverrideStore::open(&config.db_path)?;
    let chain = SubxtKusama::connect_with_retry(&config.rpc_url, &config.people_rpc_url).await;
    let prefix = config.prefix.clone();
    let event_chain = chain.clone();
    let society = Arc::new(Society::new(chain.clone(), store));

    let notifications = Arc::new(Notifications::new(
        matrix.clone(),
        room_id.clone(),
        society.notification_store(),
    ));
    let period_notifications = notifications.clone();
    let period_society = society.clone();
    let period_chain = chain.clone();
    let period_prefix = prefix.clone();
    tokio::spawn(async move {
        period_notifications
            .run_periodic(period_society, period_chain, period_prefix)
            .await;
    });

    let candidate_chain = chain.clone();
    let candidate_notifications = notifications.clone();
    let candidate_society = society.clone();
    let candidate_prefix = prefix.clone();
    tokio::spawn(async move {
        candidate_chain
            .watch_candidate_changes(|event| {
                let notifications = candidate_notifications.clone();
                let society = candidate_society.clone();
                let prefix = candidate_prefix.clone();
                async move {
                    notifications
                        .announce_event(society.as_ref(), &prefix, &event)
                        .await
                }
            })
            .await;
    });

    let events_notifications = notifications.clone();
    let events_society = society.clone();
    tokio::spawn(async move {
        event_chain
            .watch_society_events(|event| {
                let notifications = events_notifications.clone();
                let society = events_society.clone();
                let prefix = prefix.clone();
                async move {
                    notifications
                        .announce_event(society.as_ref(), &prefix, &event)
                        .await
                }
            })
            .await;
    });

    let gate = CommandGate::new(config.limits, room_id.clone(), Arc::new(SystemClock));
    let poi_dir = std::path::Path::new(&config.poi_dir);
    tokio::select! {
        result = matrix.run(&room_id, &config.prefix, society, poi_dir, gate) => result,
        signal = shutdown_signal() => {
            info!(signal = signal?, "shutting down");
            Ok(())
        }
    }
}
