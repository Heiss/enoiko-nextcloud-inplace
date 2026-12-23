//! The avatar addresses Nextcloud answers beside upstream's
//! `/index.php/avatar/{user}/{size}`: the dark variant the web client and
//! the apps ask for in dark mode, and both without `index.php`. Same
//! picture (upstream draws no dark variant), same authentication, and
//! scopeless like upstream's.

use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, State},
    http::HeaderMap,
    middleware,
    response::Response,
    routing::get,
};

use crate::application::ports::scope_ports::{Condition, Op};
use crate::application::services::scope_table::{PolicyRegistry, Site};
use crate::common::di::AppState;
use crate::interfaces::nextcloud::avatar_handler::handle_avatar;
use crate::interfaces::nextcloud::basic_auth_middleware::basic_auth_middleware;

const PATHS: [&str; 3] = [
    "/index.php/avatar/{user}/{size}/dark",
    "/avatar/{user}/{size}",
    "/avatar/{user}/{size}/dark",
];

pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut r = Router::new();
    for p in PATHS {
        r = r.route(p, get(avatar));
    }
    r.route_layer(middleware::from_fn_with_state(
        state.clone(),
        crate::interfaces::middleware::policy::policy_gate_layer,
    ))
    .layer(middleware::from_fn_with_state(state, basic_auth_middleware))
}

pub fn declare_policies(reg: &mut PolicyRegistry) {
    for p in PATHS {
        reg.declare(
            Site::Exact(Op::Rest("GET", p)),
            vec![Condition::scopeless()],
        );
    }
}

pub fn non_spec_ops() -> Vec<Op> {
    PATHS.iter().map(|p| Op::Rest("GET", p)).collect()
}

async fn avatar(
    state: State<Arc<AppState>>,
    Path((user, size)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let size = size.parse().unwrap_or(64);
    handle_avatar(state, Path((user, size)), headers).await
}
