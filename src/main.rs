use anyhow::Result;
use element_bot::chain::{Society, SubxtKusama};
use element_bot::config::Config;
use element_bot::logging;
use element_bot::matrix::{Dm, MatrixClient};
use element_bot::notifications::Notifications;
use element_bot::ratelimit::SystemClock;
use element_bot::store::OverrideStore;
use std::sync::Arc;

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
    let mut protected_rooms = std::collections::HashSet::new();
    for room in &config.protected_rooms {
        protected_rooms.insert(matrix.resolve_room_id(room).await?);
    }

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

    let dm = Dm::new(config.limits, config.matrix_user_id, room_id.clone(), protected_rooms, Arc::new(SystemClock));
    matrix
        .run(&room_id, &config.prefix, society, notifications, dm)
        .await
}
