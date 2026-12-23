//! The Nextcloud in-place layer's Rust code.
//!
//! Everything this fork adds on top of upstream Enoiko lives under this
//! module, so an upstream merge never conflicts with it. Upstream files
//! reach it only through the seams registered in
//! `inplace/docs/progress/seams.md`.

pub mod account_removal;
pub mod activity;
mod admin_password;
pub mod app_config;
mod apps;
pub mod avatars;
mod bulk_upload;
pub mod capabilities;
#[cfg(all(test, feature = "integration_tests"))]
mod chunk_order_tests;
mod dashboard;
pub mod dav;
mod direct_editing;
pub mod download_limit;
pub mod event_privacy;
pub mod federation;
pub mod file_api;
pub mod file_locks;
pub mod files;
pub mod flow;
pub mod grant_rights;
pub mod ical;
pub mod impersonate;
pub mod import;
mod language;
pub mod legacy_webdav;
pub mod limits;
pub mod link_rights;
pub mod link_web;
pub mod links;
pub mod mount_transfer;
pub mod multistatus;
pub mod nc_etags;
pub mod nc_profile;
pub mod nc_tokens;
pub mod nc_uid;
pub mod notes;
pub mod notifications;
pub mod oauth2;
pub mod oauth2_api;
pub mod ocs_format;
pub mod ocs_user;
mod outbound;
pub mod paperless;
mod password_policy;
pub mod photos;
pub mod previews;
pub mod profile;
pub mod props;
pub mod provisioning;
mod public_dav;
mod public_uploads;
pub mod push;
pub mod recommendations;
pub mod reminders;
pub mod reshare;
mod rich_workspace;
pub mod scheduling;
pub mod schema;
pub mod share_attributes;
mod share_mail;
pub mod share_mounts;
mod share_notes;
pub mod share_numbers;
pub mod share_rules;
pub mod share_web;
pub mod sharees;
pub mod shares;
pub mod sso;
pub mod subscriptions;
pub mod suspicious_login;
pub mod text_preview;
pub mod theming;
pub mod totp;
pub mod totp_api;
pub mod trash;
pub mod trash_items;
mod upcoming;
mod user_status;
pub mod video_preview;

use std::sync::Arc;

/// Every route the layer adds beside upstream's Nextcloud surface (DAV
/// front, Notes API, OCS share API, old link addresses) (one seam
/// in `interfaces/nextcloud/routes.rs`).
pub fn routes(
    state: Arc<crate::common::di::AppState>,
) -> axum::Router<Arc<crate::common::di::AppState>> {
    axum::Router::new()
        .merge(activity::routes(state.clone()))
        .merge(apps::routes(state.clone()))
        .merge(sharees::routes(state.clone()))
        .merge(flow::ocs::routes(state.clone()))
        .merge(bulk_upload::routes(state.clone()))
        .merge(dashboard::routes(state.clone()))
        .merge(dav::routes(state.clone()))
        .merge(dav::contacts_import::routes(state.clone()))
        .merge(direct_editing::routes(state.clone()))
        .merge(file_locks::routes(state.clone()))
        .merge(download_limit::routes(state.clone()))
        .merge(notes::routes(state.clone()))
        .merge(notifications::routes(state.clone()))
        .merge(paperless::routes(state.clone()))
        .merge(federation::remote_shares::routes(state.clone()))
        .merge(previews::routes(state.clone()))
        .merge(profile::ocs::routes(state.clone()))
        .merge(recommendations::routes(state.clone()))
        .merge(reminders::routes(state.clone()))
        .merge(rich_workspace::routes(state.clone()))
        .merge(user_status::routes(state.clone()))
        .merge(password_policy::routes(state.clone()))
        .merge(provisioning::routes(state.clone()))
        .merge(shares::routes(state.clone()))
        .merge(links::routes())
        .merge(theming::routes())
        .merge(public_dav::routes())
        .merge(avatars::routes(state))
        .merge(federation::public_routes())
        .merge(previews::public_routes())
        .merge(profile::ocs::public_routes())
        .merge(oauth2::routes())
        .merge(sso::routes())
}

/// Policy declarations for those routes (one seam in
/// `interfaces/api/policy_declarations.rs`).
pub fn declare_policies(reg: &mut crate::application::services::scope_table::PolicyRegistry) {
    activity::declare_policies(reg);
    bulk_upload::declare_policies(reg);
    dashboard::declare_policies(reg);
    dav::declare_policies(reg);
    dav::contacts_import::declare_policies(reg);
    direct_editing::declare_policies(reg);
    file_locks::declare_policies(reg);
    flow::ocs::declare_policies(reg);
    download_limit::declare_policies(reg);
    notes::declare_policies(reg);
    notifications::declare_policies(reg);
    paperless::declare_policies(reg);
    avatars::declare_policies(reg);
    recommendations::declare_policies(reg);
    reminders::declare_policies(reg);
    rich_workspace::declare_policies(reg);
    shares::declare_policies(reg);
    user_status::declare_policies(reg);
    password_policy::declare_policies(reg);
    provisioning::declare_policies(reg);
    apps::declare_policies(reg);
    sharees::declare_policies(reg);
    federation::remote_shares::declare_policies(reg);
    previews::declare_policies(reg);
    profile::ocs::declare_policies(reg);
    push::declare_policies(reg);
}

/// The operations of [`declare_policies`], which appear in no spec.
pub fn non_spec_ops() -> Vec<crate::application::ports::scope_ports::Op> {
    let mut ops = dav::non_spec_ops();
    ops.extend(dav::contacts_import::non_spec_ops());
    ops.extend(activity::non_spec_ops());
    ops.extend(bulk_upload::non_spec_ops());
    ops.extend(dashboard::non_spec_ops());
    ops.extend(direct_editing::non_spec_ops());
    ops.extend(file_locks::non_spec_ops());
    ops.extend(flow::ocs::non_spec_ops());
    ops.extend(download_limit::non_spec_ops());
    ops.extend(notes::non_spec_ops());
    ops.extend(notifications::non_spec_ops());
    ops.extend(paperless::non_spec_ops());
    ops.extend(avatars::non_spec_ops());
    ops.extend(recommendations::non_spec_ops());
    ops.extend(reminders::non_spec_ops());
    ops.extend(rich_workspace::non_spec_ops());
    ops.extend(shares::non_spec_ops());
    ops.extend(user_status::non_spec_ops());
    ops.extend(password_policy::non_spec_ops());
    ops.extend(provisioning::non_spec_ops());
    ops.extend(apps::non_spec_ops());
    ops.extend(sharees::non_spec_ops());
    ops.extend(federation::remote_shares::non_spec_ops());
    ops.extend(previews::non_spec_ops());
    ops.extend(profile::ocs::non_spec_ops());
    ops.extend(push::non_spec_ops());
    ops
}

/// How often the layer looks for due reminders and calendar subscriptions.
const TICK: std::time::Duration = std::time::Duration::from_secs(30);

/// How often queued activity is fanned out to the streams, and how often
/// old activity is swept.
const ACTIVITY_TICK: std::time::Duration = std::time::Duration::from_secs(3);
/// How often queued push notifications go to the proxies.
const PUSH_TICK: std::time::Duration = std::time::Duration::from_secs(2);
const ACTIVITY_EXPIRY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Start the layer's background work (one seam in `main.rs`): sending due
/// reminders, fanning out activity, judging sign-ins and refreshing calendar
/// subscriptions. Loops of their own
/// rather than jobs of upstream's scheduler, which runs one job at a time: a
/// reminder must not wait for hours of maintenance, or for a slow feed.
pub fn start_background(state: Arc<crate::common::di::AppState>) {
    let Some(pool) = state.db_pool.clone() else {
        return;
    };
    flow::context::set_origin(&state.core.config.base_url());
    tokio::spawn(flow::run(state.clone(), pool.clone()));
    tokio::spawn(photos::facts::run(state.clone(), pool.clone()));
    let (s, p) = (state.clone(), pool.clone());
    tokio::spawn(async move {
        loop {
            if let Err(e) = reminders::send_due(&s, &p).await {
                tracing::warn!(target: "oxicloud::inplace", error = %e, "reminders not sent");
            }
            tokio::time::sleep(TICK).await;
        }
    });
    let p = pool.clone();
    tokio::spawn(async move {
        let mut last_expiry = std::time::Instant::now() - ACTIVITY_EXPIRY;
        loop {
            match activity::drain(&p).await {
                // Something was queued: look again at once until empty.
                Ok(n) if n > 0 => continue,
                Ok(_) => {}
                Err(e) => tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "activity not fanned out"),
            }
            if last_expiry.elapsed() >= ACTIVITY_EXPIRY {
                last_expiry = std::time::Instant::now();
                if let Err(e) = activity::expire(&p).await {
                    tracing::warn!(target: "oxicloud::inplace", error = %e, "activity not expired");
                }
            }
            tokio::time::sleep(ACTIVITY_TICK).await;
        }
    });
    let (s, p) = (state.clone(), pool.clone());
    tokio::spawn(async move {
        let mut last_expiry = std::time::Instant::now() - ACTIVITY_EXPIRY;
        loop {
            match suspicious_login::drain(&s, &p).await {
                Ok(n) if n > 0 => continue,
                Ok(_) => {}
                Err(e) => tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "sign-ins not judged"),
            }
            if last_expiry.elapsed() >= ACTIVITY_EXPIRY {
                last_expiry = std::time::Instant::now();
                if let Err(e) = suspicious_login::expire(&p).await {
                    tracing::warn!(target: "oxicloud::inplace", error = %e,
                        "sign-in history not expired");
                }
            }
            tokio::time::sleep(ACTIVITY_TICK).await;
        }
    });
    let (s, p) = (state.clone(), pool.clone());
    tokio::spawn(async move {
        let mut last_expiry = std::time::Instant::now() - ACTIVITY_EXPIRY;
        loop {
            match dav::contacts_interaction::drain(&s, &p).await {
                Ok(n) if n > 0 => continue,
                Ok(_) => {}
                Err(e) => tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "recently contacted not updated"),
            }
            if last_expiry.elapsed() >= ACTIVITY_EXPIRY {
                last_expiry = std::time::Instant::now();
                if let Err(e) = dav::contacts_interaction::expire(&p).await {
                    tracing::warn!(target: "oxicloud::inplace", error = %e,
                        "recently contacted not expired");
                }
            }
            tokio::time::sleep(ACTIVITY_TICK).await;
        }
    });
    let (s, p) = (state.clone(), pool.clone());
    tokio::spawn(async move {
        loop {
            match push::drain(&s, &p).await {
                // Something was queued: look again at once until empty.
                Ok(n) if n > 0 => continue,
                Ok(_) => {}
                Err(e) => tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "push notifications not sent"),
            }
            tokio::time::sleep(PUSH_TICK).await;
        }
    });
    tokio::spawn(async move {
        loop {
            if let Err(e) = subscriptions::refresh_due(&state, &pool).await {
                tracing::warn!(target: "oxicloud::inplace", error = %e,
                    "calendar subscriptions not refreshed");
            }
            tokio::time::sleep(TICK).await;
        }
    });
}
