use tokio::sync::Mutex;

use actix_web::{
    post,
    web::{self, Data},
    HttpResponse, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{auth::authenticated_user::AuthenticatedUser, hydro::Hydro, util::ApiResponse};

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
#[tracing::instrument(skip(_user, hydro))]
pub async fn heater(
    params: web::Json<HeaterParams>,
    _user: AuthenticatedUser,
    hydro: Data<Mutex<Hydro>>,
) -> Result<HttpResponse> {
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
