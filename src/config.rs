use dotenv::dotenv;
use serde::Deserialize;
use std::env;

use crate::hydro::{pool_pump::PoolPumpSpeed, thermostat::ABSOLUTE_MAX_F, weather::WeatherConfig};

#[derive(Clone, Debug, Deserialize)]
pub struct Settings {
    pub console: ConsoleConfig,
    pub database_path: String,
    pub hydro: HydroConfig,
    pub jwt_secret: String,
    pub mailer: MailerConfig,
    pub server: ServerConfig,
    pub telemetry: TelemetryConfig,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConsoleConfig {
    pub report_freq_secs: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HeaterConfig {
    pub control_pin: u8,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HydroConfig {
    pub garden: GardenConfig,
    pub heater: HeaterConfig,
    pub pool_controller: PoolControllerConfig,
    pub pool_pump: PoolPumpConfig,
    pub sump: SumpConfig,
    pub thermostat: ThermostatSettings,
    pub weather: WeatherConfig,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GardenConfig {
    pub enabled: bool,
    pub solenoid_pin: u8,
    pub process_frequency_sec: u64,
    pub max_seconds_runtime: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MailerConfig {
    pub auth_token: String,
    pub error_contact: String,
    pub server_url: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PoolControllerConfig {
    pub enabled: bool,
    pub port: Option<String>,
    /// Listen only. The default, so that control has to be asked for.
    pub read_only: bool,
    /// How long the bus may be silent before its state counts as out of date.
    pub stale_secs: u64,
    /// Whether to email about trouble, as well as showing it in the app.
    pub email_alerts: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ThermostatSettings {
    pub enabled: bool,
    /// Log decisions without switching the heater. The default.
    pub dry_run: bool,
    /// Speeds that give the heater enough flow. Empty means never heat.
    pub speeds: Vec<PoolPumpSpeed>,
    pub max_pool_f: f32,
    pub max_spa_f: f32,
    pub min_air_f: f32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PoolPumpConfig {
    pub low_pin: u8,
    pub med_pin: u8,
    pub high_pin: u8,
    pub max_pin: u8,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ServerConfig {
    pub allow_localhost_cors: bool,
    /// Exact origins the browser app is served from, e.g.
    /// `https://nimbus.example.com`. Comma-separated in
    /// `SERVER_ALLOWED_ORIGINS`.
    pub allowed_origins: Vec<String>,
    pub host: String,
    pub port: u16,
    pub public_host: String,
    /// Canonical base URL of the browser app, e.g. `https://nimbus.example.com`.
    /// Used to build links mailed to users (invites, password resets), which
    /// must land on the front end rather than this API. Set via
    /// `PUBLIC_APP_URL`.
    pub public_app_url: String,
    pub access_token_duration_minutes: u16,
    pub refresh_token_duration_days: u8,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SumpConfig {
    pub enabled: bool,
    pub high_sensor_pin: u8,
    pub low_sensor_pin: u8,
    pub pump_control_pin: u8,
    pub pump_shutoff_delay: u64,
    pub pump_max_runtime: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelemetryConfig {
    pub api_key: String,
    pub receiver_url: String,
}

impl Settings {
    pub fn new() -> Self {
        set_application_environment();

        let database_path = load_system_var("DATABASE_PATH");
        let jwt_secret = load_system_var("JWT_SECRET");
        let server_host = load_system_var("SERVER_HOST");
        let server_port: u16 = load_system_var("SERVER_PORT")
            .parse()
            .expect("SERVER_PORT must be a 16-bit unsigned integer.");

        Settings {
            console: ConsoleConfig {
                report_freq_secs: env::var("CONSOLE_REPORT_FREQ_SECS")
                    .unwrap_or_else(|_| "5".to_string())
                    .parse()
                    .expect("CONSOLE_REPORT_FREQ_SECS must be a number."),
            },
            database_path,
            hydro: HydroConfig {
                garden: Self::garden_config().expect("Could not load garden config."),
                heater: HeaterConfig {
                    control_pin: load_system_var("HEATER_CONTROL_PIN")
                        .parse()
                        .expect("HEATER_CONTROL_PIN must be a number."),
                },
                pool_controller: Self::pool_controller_config(),
                pool_pump: PoolPumpConfig {
                    low_pin: load_system_var("POOL_PUMP_LOW_PIN")
                        .parse()
                        .expect("POOL_PUMP_LOW_PIN must be a number."),
                    med_pin: load_system_var("POOL_PUMP_MED_PIN")
                        .parse()
                        .expect("POOL_PUMP_MED_PIN must be a number."),
                    high_pin: load_system_var("POOL_PUMP_HIGH_PIN")
                        .parse()
                        .expect("POOL_PUMP_HIGH_PIN must be a number."),
                    max_pin: load_system_var("POOL_PUMP_MAX_PIN")
                        .parse()
                        .expect("POOL_PUMP_MAX_PIN must be a number."),
                },
                sump: Self::sump_config().expect("Could not load sump config."),
                thermostat: thermostat_settings(|name| env::var(name).ok()),
                weather: Self::weather_config(),
            },
            jwt_secret,
            mailer: MailerConfig {
                auth_token: load_system_var("MAILER_AUTH_TOKEN"),
                error_contact: load_system_var("MAILER_ERROR_CONTACT"),
                server_url: load_system_var("MAILER_SERVER_URL"),
            },
            server: ServerConfig {
                allow_localhost_cors: load_system_var("SERVER_ALLOW_LOCALHOST_CORS")
                    .parse()
                    .expect("SERVER_ALLOW_LOCALHOST_CORS must be a boolean."),
                allowed_origins: parse_allowed_origins(
                    &env::var("SERVER_ALLOWED_ORIGINS").unwrap_or_default(),
                ),
                host: server_host,
                port: server_port,
                public_host: load_system_var("PUBLIC_HOST"),
                public_app_url: load_system_var("PUBLIC_APP_URL")
                    .trim_end_matches('/')
                    .to_string(),
                access_token_duration_minutes: env::var("SERVER_ACCESS_TOKEN_DURATION_MINUTES")
                    .unwrap_or_else(|_| "15".to_string())
                    .parse()
                    .expect("SERVER_ACCESS_TOKEN_DURATION_MINUTES must be a number."),
                refresh_token_duration_days: env::var("SERVER_REFRESH_TOKEN_DURATION_DAYS")
                    .unwrap_or_else(|_| "30".to_string())
                    .parse()
                    .expect("SERVER_REFRESH_TOKEN_DURATION_DAYS must be a number."),
            },
            telemetry: TelemetryConfig {
                api_key: load_system_var("TELEMETRY_API_KEY"),
                receiver_url: load_system_var("TELEMETRY_RECEIVER_URL"),
            },
        }
    }

    fn garden_config() -> Option<GardenConfig> {
        let enabled: bool = load_system_var("GARDEN_ENABLED")
            .parse()
            .expect("GARDEN_ENABLED must be a boolean.");
        let solenoid_pin: u8 = load_system_var("GARDEN_SOLENOID_PIN")
            .parse()
            .expect("GARDEN_SOLENOID_PIN must be a number.");
        let process_frequency_sec: u64 = load_system_var("GARDEN_PROCESS_FREQ_SEC")
            .parse()
            .expect("GARDEN_PROCESS_FREQ_SEC must be a number.");
        let max_seconds_runtime: u32 = load_system_var("GARDEN_MAX_RUNTIME_SEC")
            .parse()
            .expect("GARDEN_MAX_RUNTIME_SEC must be a number.");

        Some(GardenConfig {
            enabled,
            solenoid_pin,
            process_frequency_sec,
            max_seconds_runtime,
        })
    }

    /// Every value is optional, and a bad one falls back to its default instead
    /// of panicking: a typo here must not take the sump down with it.
    fn pool_controller_config() -> PoolControllerConfig {
        PoolControllerConfig {
            enabled: env::var("POOL_CONTROLLER_ENABLED")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(false),
            port: env::var("POOL_CONTROLLER_PORT")
                .ok()
                .filter(|port| !port.is_empty()),
            read_only: env::var("POOL_CONTROLLER_READ_ONLY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(true),
            stale_secs: env::var("POOL_CONTROLLER_STALE_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            email_alerts: env::var("POOL_ALERT_EMAILS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(true),
        }
    }

    fn weather_config() -> WeatherConfig {
        // If WEATHER_ENABLED is unset or false, fall back to a fully-defaulted
        // disabled config — no other env vars are required for that case.
        let enabled = env::var("WEATHER_ENABLED")
            .ok()
            .and_then(|v| v.parse::<bool>().ok())
            .unwrap_or(false);

        if !enabled {
            return WeatherConfig::disabled();
        }

        WeatherConfig {
            enabled: true,
            latitude: load_system_var("WEATHER_LATITUDE")
                .parse()
                .expect("WEATHER_LATITUDE must be a number."),
            longitude: load_system_var("WEATHER_LONGITUDE")
                .parse()
                .expect("WEATHER_LONGITUDE must be a number."),
            past_hours: env::var("WEATHER_PAST_HOURS")
                .unwrap_or_else(|_| "24".to_string())
                .parse()
                .expect("WEATHER_PAST_HOURS must be a number."),
            forecast_hours: env::var("WEATHER_FORECAST_HOURS")
                .unwrap_or_else(|_| "12".to_string())
                .parse()
                .expect("WEATHER_FORECAST_HOURS must be a number."),
            threshold_mm: env::var("WEATHER_THRESHOLD_MM")
                .unwrap_or_else(|_| "5.0".to_string())
                .parse()
                .expect("WEATHER_THRESHOLD_MM must be a number."),
            forecast_weight: env::var("WEATHER_FORECAST_WEIGHT")
                .unwrap_or_else(|_| "0.5".to_string())
                .parse()
                .expect("WEATHER_FORECAST_WEIGHT must be a number."),
            active_rain_mm: env::var("WEATHER_ACTIVE_RAIN_MM")
                .unwrap_or_else(|_| "0.3".to_string())
                .parse()
                .expect("WEATHER_ACTIVE_RAIN_MM must be a number."),
            cache_ttl_secs: env::var("WEATHER_CACHE_TTL_SECS")
                .unwrap_or_else(|_| "900".to_string())
                .parse()
                .expect("WEATHER_CACHE_TTL_SECS must be a number."),
        }
    }

    fn sump_config() -> Option<SumpConfig> {
        let enabled: bool = load_system_var("SUMP_ENABLED")
            .parse()
            .expect("SUMP_ENABLED must be a boolean.");

        let high_sensor_pin: u8 = load_system_var("SUMP_HIGH_SENSOR_PIN")
            .parse()
            .expect("SUMP_HIGH_SENSOR_PIN must be a number.");
        let low_sensor_pin: u8 = load_system_var("SUMP_LOW_SENSOR_PIN")
            .parse()
            .expect("SUMP_LOW_SENSOR_PIN must be a number.");
        let pump_control_pin: u8 = load_system_var("SUMP_CONTROL_PIN")
            .parse()
            .expect("SUMP_CONTROL_PIN must be a number.");
        let pump_max_runtime = load_system_var("SUMP_PUMP_MAX_RUNTIME")
            .parse()
            .expect("SUMP_PUMP_MAX_RUNTIME must be a number.");
        let pump_shutoff_delay: u64 = load_system_var("SUMP_SHUTOFF_DELAY")
            .parse()
            .expect("SUMP_SHUTOFF_DELAY must be a number.");

        if pump_shutoff_delay >= 5 {
            panic!("SUMP_SHUTOFF_DELAY must be 5 seconds or less.");
        }

        Some(SumpConfig {
            enabled,
            high_sensor_pin,
            low_sensor_pin,
            pump_control_pin,
            pump_shutoff_delay,
            pump_max_runtime,
        })
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self::new()
    }
}

/// Never panics, for the sake of the sump. But a bad value turns the thermostat
/// off instead of using the default, which may be hotter than what was meant.
fn thermostat_settings(var: impl Fn(&str) -> Option<String>) -> ThermostatSettings {
    let off = ThermostatSettings {
        enabled: false,
        dry_run: true,
        speeds: vec![],
        max_pool_f: 90.0,
        max_spa_f: ABSOLUTE_MAX_F,
        min_air_f: 50.0,
    };

    parse_thermostat_settings(&off, var).unwrap_or_else(|name| {
        // The log isn't running yet.
        eprintln!("{name} is not valid. The thermostat stays off.");
        off
    })
}

/// The error is the name of the bad variable.
fn parse_thermostat_settings(
    defaults: &ThermostatSettings,
    var: impl Fn(&str) -> Option<String>,
) -> Result<ThermostatSettings, &'static str> {
    let flag = |name, default| match var(name) {
        Some(value) => value.trim().parse::<bool>().map_err(|_| name),
        None => Ok(default),
    };
    let degrees = |name, default| match var(name) {
        Some(value) => match value.trim().parse::<f32>() {
            Ok(value) if value.is_finite() => Ok(value),
            _ => Err(name),
        },
        None => Ok(default),
    };
    let speeds = var("THERMOSTAT_SPEEDS").unwrap_or_default();

    Ok(ThermostatSettings {
        enabled: flag("THERMOSTAT_ENABLED", defaults.enabled)?,
        dry_run: flag("THERMOSTAT_DRY_RUN", defaults.dry_run)?,
        speeds: speeds
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| match name {
                "low" => Ok(PoolPumpSpeed::Low),
                "med" => Ok(PoolPumpSpeed::Med),
                "high" => Ok(PoolPumpSpeed::High),
                "max" => Ok(PoolPumpSpeed::Max),
                _ => Err("THERMOSTAT_SPEEDS"),
            })
            .collect::<Result<_, _>>()?,
        max_pool_f: degrees("THERMOSTAT_MAX_POOL_F", defaults.max_pool_f)?,
        max_spa_f: degrees("THERMOSTAT_MAX_SPA_F", defaults.max_spa_f)?,
        min_air_f: degrees("THERMOSTAT_MIN_AIR_F", defaults.min_air_f)?,
    })
}

/// Splits the comma-separated origin list, dropping blanks and any trailing
/// slash so `https://app.example.com/` matches the `Origin` header, which
/// never carries one.
fn parse_allowed_origins(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|origin| origin.trim().trim_end_matches('/'))
        .filter(|origin| !origin.is_empty())
        .map(|origin| origin.to_string())
        .collect()
}

fn load_system_var(env: &str) -> String {
    env::var(env).unwrap_or_else(|_| panic!("{} environment variable not found.", env))
}

fn set_application_environment() {
    if std::env::var("RPSUMP_TEST").is_ok() {
        dotenv::from_filename(".env.test").ok();
        return;
    }

    dotenv().ok();
}

#[cfg(test)]
mod tests {
    use super::{parse_allowed_origins, thermostat_settings, PoolPumpSpeed};

    #[test]
    fn the_thermostat_is_off_and_dry_by_default() {
        let settings = thermostat_settings(|_| None);
        assert!(!settings.enabled && settings.dry_run && settings.speeds.is_empty());
    }

    #[test]
    fn reads_thermostat_settings() {
        let settings = thermostat_settings(|name| match name {
            "THERMOSTAT_ENABLED" => Some("true".into()),
            "THERMOSTAT_DRY_RUN" => Some("false".into()),
            "THERMOSTAT_SPEEDS" => Some("low, max".into()),
            "THERMOSTAT_MAX_SPA_F" => Some("101".into()),
            _ => None,
        });
        assert!(settings.enabled && !settings.dry_run);
        assert_eq!(settings.speeds, [PoolPumpSpeed::Low, PoolPumpSpeed::Max]);
        assert_eq!(settings.max_spa_f, 101.0);
    }

    #[test]
    fn a_bad_thermostat_setting_keeps_it_off() {
        for (bad, value) in [
            ("THERMOSTAT_MAX_SPA_F", "1O1"),
            ("THERMOSTAT_MAX_POOL_F", "NaN"),
            ("THERMOSTAT_SPEEDS", "low,fast"),
            ("THERMOSTAT_DRY_RUN", "yes"),
        ] {
            let settings = thermostat_settings(|name| match name {
                "THERMOSTAT_ENABLED" => Some("true".into()),
                _ if name == bad => Some(value.into()),
                _ => None,
            });
            assert!(!settings.enabled, "{bad}");
        }
    }

    #[test]
    fn splits_and_normalizes_origins() {
        assert_eq!(
            parse_allowed_origins("https://a.example.com/, http://b.example.com"),
            vec!["https://a.example.com", "http://b.example.com"]
        );
    }

    #[test]
    fn an_unset_list_allows_nothing() {
        assert!(parse_allowed_origins("").is_empty());
        assert!(parse_allowed_origins("  ,  ").is_empty());
    }
}
