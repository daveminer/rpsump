use actix_web::{get, web::Data, HttpResponse, Result};

use crate::{auth::authenticated_user::AuthenticatedUser, hydro::pool_controller::PoolController};

#[get("/pool/status")]
#[tracing::instrument(skip(_user, pool_controller))]
pub async fn pool_status(
    _user: AuthenticatedUser,
    pool_controller: Data<PoolController>,
) -> Result<HttpResponse> {
    Ok(HttpResponse::Ok().json(pool_controller.status()))
}
