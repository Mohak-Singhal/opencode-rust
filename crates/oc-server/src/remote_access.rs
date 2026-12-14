//! Managed policy that turns off remote access (`server/src/remote-access.ts`, v2.4.6 #68919).
//!
//! While an `experimental.server.pair` statement denies `*`, requests from other machines and from paired devices are
//! refused with `403 ForbiddenError`, and pairing (`server.pair`, `server.connect`) is refused for everyone. Tunnel
//! traffic arrives over loopback, so a device on the tunnel is stopped by its paired session, and the tunnel itself
//! does not start (see [`crate::server::RunningServer::remote_access_denied`]).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::app::App;
use crate::auth::{Auth, credential_from_request};
use crate::error::ApiError;
use crate::router::parse_query;

/// The denial as a `403 ForbiddenError`, if managed policy turns remote access off.
pub(crate) async fn check(app: &App) -> Result<(), ApiError> {
    match app.backend.remote_access_denied().await? {
        Some(message) => Err(ApiError::forbidden(message)),
        None => Ok(()),
    }
}

/// The global middleware (`RemoteAccess.layer`): only requests from another machine or a paired device read the
/// policy.
pub(crate) async fn guard(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    let query = parse_query(req.uri().query());
    if !remote_peer(peer) && !paired_request(&app.auth, &query, req.headers()) {
        return next.run(req).await;
    }
    match check(&app).await {
        Ok(()) => next.run(req).await,
        Err(error) => error.into_response(),
    }
}

/// Requests without a socket (in-process routes) have no peer address; loopback peers are this machine.
fn remote_peer(peer: Option<SocketAddr>) -> bool {
    peer.is_some_and(|addr| !loopback(addr))
}

/// `/^(127\.|::1$|::ffff:127\.)/`
fn loopback(addr: SocketAddr) -> bool {
    match addr {
        SocketAddr::V4(v4) => v4.ip().octets()[0] == 127,
        SocketAddr::V6(v6) => {
            let ip = v6.ip();
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.octets()[0] == 127)
        }
    }
}

/// `pairedRequest`: whether the request signs in with a session a pairing link issued rather than the server
/// password, which wins.
fn paired_request(auth: &Auth, query: &[(String, String)], headers: &HeaderMap) -> bool {
    let credential = credential_from_request(query, headers);
    let session = auth.verify_session(&credential.password);
    if !session && auth.authorized(&credential) {
        return false;
    }
    session || auth.authorized_cookie(headers)
}

#[cfg(test)]
mod tests;
