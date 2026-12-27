use actix_web::{
    delete, get, post,
    web::{Data, Json, Query, ServiceConfig},
    HttpResponse, Result,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    auth::authenticated_user::AuthenticatedUser,
    controllers::auth::helpers::error_response as server_error,
    hydro::{
        pool_alerts::Alert,
        pool_controller::{
            control::{ControlError, Equipment, MenuKey, Outcome, TargetMode},
            state::Blocked,
            status::PoolStatus,
        },
        pool_heat::HeatStatus,
        pool_history::summarize,
        pool_ready::{ReadyBy, ReadyStatus},
        pool_system::PoolSystem,
        thermostat::HeatRequest,
    },
    repository::Repo,
    util::ApiResponse,
};

/// A month of samples is as much as the Pi should load for one request.
const MAX_HISTORY_HOURS: i64 = 31 * 24;

pub fn pool_routes(cfg: &mut ServiceConfig) {
    cfg.service(pool_status)
        .service(pool_mode)
        .service(pool_equipment)
        .service(pool_key)
        .service(pool_heat)
        .service(set_pool_ready)
        .service(cancel_pool_ready)
        .service(pool_history);
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FullStatus {
    #[serde(flatten)]
    controller: PoolStatus,
    alerts: Vec<Alert>,
    /// `null` when the thermostat is disabled.
    heat: Option<HeatStatus>,
    /// Whether "ready by" can be used.
    can_plan: bool,
    ready: Option<ReadyStatus>,
}

#[derive(Debug, Deserialize)]
pub struct PoolModeParams {
    pub mode: TargetMode,
}

#[derive(Debug, Deserialize)]
pub struct PoolEquipmentParams {
    pub name: Equipment,
    pub on: bool,
}

#[derive(Debug, Deserialize)]
pub struct PoolKeyParams {
    pub key: MenuKey,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolHeatParams {
    pub enabled: bool,
    pub pool_f: f32,
    pub spa_f: f32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolReadyParams {
    pub at: DateTime<Utc>,
    pub spa_f: f32,
}

#[derive(Debug, Deserialize)]
pub struct PoolHistoryParams {
    pub hours: Option<i64>,
}

#[get("/status")]
#[tracing::instrument(skip(_user, pool))]
pub async fn pool_status(_user: AuthenticatedUser, pool: Data<PoolSystem>) -> Result<HttpResponse> {
    Ok(HttpResponse::Ok().json(FullStatus {
        controller: pool.controller.status(),
        alerts: pool.alerts.current(),
        heat: pool.heat.as_ref().map(|heat| heat.status()),
        can_plan: pool.ready.is_some(),
        ready: pool.ready.as_ref().and_then(ReadyBy::status),
    }))
}

/// Answers 202 as soon as the change starts: it takes most of a minute.
/// `modeChange` in `/pool/status` says how it is going.
#[post("/mode")]
#[tracing::instrument(skip(_user, pool))]
pub async fn pool_mode(
    params: Json<PoolModeParams>,
    _user: AuthenticatedUser,
    pool: Data<PoolSystem>,
) -> Result<HttpResponse> {
    let result = pool
        .controller
        .controls()
        .and_then(|controls| controls.start_mode_change(params.mode));

    Ok(match result {
        Ok(Outcome::Changed) => HttpResponse::Accepted().json(json!({"status": "started"})),
        Ok(Outcome::AlreadyDone) => ok(),
        Err(e) => error_response(e),
    })
}

/// Answers once the panel confirms it.
#[post("/equipment")]
#[tracing::instrument(skip(_user, pool))]
pub async fn pool_equipment(
    params: Json<PoolEquipmentParams>,
    _user: AuthenticatedUser,
    pool: Data<PoolSystem>,
) -> Result<HttpResponse> {
    let result = match pool.controller.controls() {
        Ok(controls) => controls.set(params.name, params.on).await,
        Err(e) => Err(e),
    };

    Ok(match result {
        Ok(_) => ok(),
        Err(e) => error_response(e),
    })
}

/// Answers once the key is sent. The display shows whether it had an effect.
#[post("/key")]
#[tracing::instrument(skip(_user, pool))]
pub async fn pool_key(
    params: Json<PoolKeyParams>,
    _user: AuthenticatedUser,
    pool: Data<PoolSystem>,
) -> Result<HttpResponse> {
    let result = match pool.controller.controls() {
        Ok(controls) => controls.press_menu_key(params.key).await,
        Err(e) => Err(e),
    };

    Ok(match result {
        Ok(()) => ok(),
        Err(e) => error_response(e),
    })
}

#[post("/heat")]
#[tracing::instrument(skip(_user, pool))]
pub async fn pool_heat(
    params: Json<PoolHeatParams>,
    _user: AuthenticatedUser,
    pool: Data<PoolSystem>,
) -> Result<HttpResponse> {
    let Some(heat) = &pool.heat else {
        return Ok(ApiResponse::conflict(
            "The thermostat is turned off on the server.".into(),
        ));
    };
    let result = heat.set(HeatRequest {
        enabled: params.enabled,
        pool_f: params.pool_f,
        spa_f: params.spa_f,
    });

    Ok(match result {
        Ok(()) => ok(),
        Err(message) => ApiResponse::bad_request(message),
    })
}

/// Replaces any earlier plan.
#[post("/ready")]
#[tracing::instrument(skip(_user, pool))]
pub async fn set_pool_ready(
    params: Json<PoolReadyParams>,
    _user: AuthenticatedUser,
    pool: Data<PoolSystem>,
) -> Result<HttpResponse> {
    let Some(ready) = &pool.ready else {
        return Ok(ApiResponse::conflict(
            "This needs the thermostat and pool controls, which are turned off on the server."
                .into(),
        ));
    };

    Ok(match ready.set(params.at, params.spa_f) {
        Ok(()) => ok(),
        Err(message) => ApiResponse::bad_request(message),
    })
}

#[delete("/ready")]
#[tracing::instrument(skip(_user, pool))]
pub async fn cancel_pool_ready(
    _user: AuthenticatedUser,
    pool: Data<PoolSystem>,
) -> Result<HttpResponse> {
    if let Some(ready) = &pool.ready {
        ready.cancel();
    }
    Ok(ok())
}

#[get("/history")]
#[tracing::instrument(skip(_user, repo))]
pub async fn pool_history(
    params: Query<PoolHistoryParams>,
    _user: AuthenticatedUser,
    repo: Data<Repo>,
) -> Result<HttpResponse> {
    let hours = params.hours.unwrap_or(24);
    if !(1..=MAX_HISTORY_HOURS).contains(&hours) {
        return Ok(ApiResponse::bad_request(format!(
            "Choose from 1 to {MAX_HISTORY_HOURS} hours."
        )));
    }

    let to = Utc::now().naive_utc();
    let from = to - TimeDelta::hours(hours);

    Ok(match repo.pool_samples_since(from).await {
        Ok(samples) => HttpResponse::Ok().json(summarize(&samples, from, to)),
        Err(e) => server_error(e, "Could not get the pool's history"),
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
