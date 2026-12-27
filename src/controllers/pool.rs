use actix_web::{
    get, post,
    web::{Data, Json},
    HttpResponse, Result,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    auth::authenticated_user::AuthenticatedUser,
    hydro::pool_controller::{
        control::{ControlError, Outcome, TargetMode},
        state::Blocked,
        PoolController,
    },
    util::ApiResponse,
};

#[derive(Debug, Deserialize)]
pub struct PoolModeParams {
    pub mode: TargetMode,
}

#[derive(Debug, Deserialize)]
pub struct PoolLightParams {
    pub on: bool,
}

#[get("/pool/status")]
#[tracing::instrument(skip(_user, pool_controller))]
pub async fn pool_status(
    _user: AuthenticatedUser,
    pool_controller: Data<PoolController>,
) -> Result<HttpResponse> {
    Ok(HttpResponse::Ok().json(pool_controller.status()))
}

/// Answers 202 as soon as the change starts: it takes most of a minute.
/// `modeChange` in `/pool/status` says how it is going.
#[post("/pool/mode")]
#[tracing::instrument(skip(_user, pool_controller))]
pub async fn pool_mode(
    params: Json<PoolModeParams>,
    _user: AuthenticatedUser,
    pool_controller: Data<PoolController>,
) -> Result<HttpResponse> {
    let result = pool_controller
        .controls()
        .and_then(|controls| controls.start_mode_change(params.mode));

    Ok(match result {
        Ok(Outcome::Changed) => HttpResponse::Accepted().json(json!({"status": "started"})),
        Ok(Outcome::AlreadyDone) => ok(),
        Err(e) => error_response(e),
    })
}

/// Answers once the panel confirms the light.
#[post("/pool/light")]
#[tracing::instrument(skip(_user, pool_controller))]
pub async fn pool_light(
    params: Json<PoolLightParams>,
    _user: AuthenticatedUser,
    pool_controller: Data<PoolController>,
) -> Result<HttpResponse> {
    let result = match pool_controller.controls() {
        Ok(controls) => controls.set_light(params.on).await,
        Err(e) => Err(e),
    };

    Ok(match result {
        Ok(_) => ok(),
        Err(e) => error_response(e),
    })
}

fn ok() -> HttpResponse {
    HttpResponse::Ok().json(json!({"status": "ok"}))
}

/// 409 means "not in this state"; 503 means the controller can't be reached.
fn error_response(error: ControlError) -> HttpResponse {
    tracing::warn!("Pool change refused or failed: {error}");
    let message = error.to_string();

    match error {
        ControlError::Blocked(Blocked::NoContact) | ControlError::NoReaction => {
            ApiResponse::service_unavailable(message)
        }
        _ => ApiResponse::conflict(message),
    }
}
