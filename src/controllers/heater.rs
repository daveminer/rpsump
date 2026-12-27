use tokio::sync::Mutex;

use actix_web::{
    post,
    web::{self, Data},
    HttpResponse, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    auth::authenticated_user::AuthenticatedUser,
    hydro::{pool_system::PoolSystem, Hydro},
    util::ApiResponse,
};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeaterLevel {
    Off,
    On,
}

#[derive(Debug, Deserialize)]
pub struct HeaterParams {
    pub switch: HeaterLevel,
}

#[post("/heater")]
#[tracing::instrument(skip(_user, hydro, pool))]
pub async fn heater(
    params: web::Json<HeaterParams>,
    _user: AuthenticatedUser,
    hydro: Data<Mutex<Hydro>>,
    pool: Data<PoolSystem>,
) -> Result<HttpResponse> {
    if let Some(heat) = pool.heat.as_ref().filter(|heat| heat.owns_heater()) {
        match params.switch {
            HeaterLevel::On => {
                return Ok(ApiResponse::conflict(
                    "The thermostat controls the heater. Set a target instead.".into(),
                ));
            }
            // Before the relay. A decision already being made could still close
            // it again, until the next one 5 seconds later.
            HeaterLevel::Off => heat.disable(),
        }
    }

    let mut hydro = hydro.lock().await;

    match params.switch {
        HeaterLevel::On => {
            if !hydro.heater.on().await {
                return Ok(ApiResponse::conflict(
                    "The heater stays off while the pool changes mode.".into(),
                ));
            }
        }
        HeaterLevel::Off => hydro.heater.off().await,
    };

    tracing::info!("Heater status changed: {:?}", params.switch);

    Ok(HttpResponse::Ok().json(json!({"status":"ok"})))
}
