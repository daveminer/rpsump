use chrono::NaiveDateTime;
use diesel::prelude::*;

use crate::schema::pool_sample;

/// What the pool was doing at one moment. Times are UTC.
#[derive(Clone, Debug, Insertable, PartialEq, Queryable, Selectable)]
#[diesel(table_name = pool_sample)]
pub struct PoolSample {
    pub created_at: NaiveDateTime,
    pub mode: Option<String>,
    pub water_f: Option<f32>,
    pub air_f: Option<f32>,
    pub pump_running: bool,
    pub pump_speed: String,
    pub heater_on: bool,
}
