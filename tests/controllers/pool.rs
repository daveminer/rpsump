use rpsump::repository::models::pool_sample::PoolSample;
use rpsump::test_fixtures::gpio::build_mock_gpio;
use serde_json::{json, Value};

use crate::common::test_app::{spawn_app, spawn_app_with, TestApp};
use crate::controllers::user_params;

async fn get_status(app: &TestApp) -> Value {
    let response = app.get_pool_status(login(app).await).await;
    assert!(response.status().is_success());
    response.json().await.unwrap()
}

#[tokio::test]
async fn pool_status_is_off_by_default() {
    let app = spawn_app(&build_mock_gpio()).await;
    let status = get_status(&app).await;

    assert_eq!(status["enabled"], false);
    assert_eq!(status["stale"], true);
    assert_eq!(status["mode"], Value::Null);
}

/// A missing adapter must never keep the app, and so the sump, from running.
#[tokio::test]
async fn app_runs_without_the_adapter() {
    for port in [None, Some("/dev/does-not-exist".to_string())] {
        let app = spawn_app_with(&build_mock_gpio(), |settings| {
            settings.hydro.pool_controller.enabled = true;
            settings.hydro.pool_controller.port = port;
        })
        .await;
        let status = get_status(&app).await;

        assert_eq!(status["enabled"], true);
        assert_eq!(status["connected"], false);
        assert_eq!(status["stale"], true);
    }
}

#[tokio::test]
async fn pool_status_failed_no_auth() {
    let app = spawn_app(&build_mock_gpio()).await;
    let response = app.get_pool_status("invalid-token".to_string()).await;
    assert!(response.status().is_client_error());
}

async fn login(app: &TestApp) -> String {
    let login: Value = app.post_login(&user_params()).await.json().await.unwrap();
    login["token"].as_str().unwrap().to_string()
}

async fn post(app: &TestApp, token: &str, control: &str, body: Value) -> u16 {
    app.post_pool(token, control, body).await.status().as_u16()
}

const CONTROLS: [(&str, &str); 3] = [
    ("mode", r#"{"mode": "spa"}"#),
    ("equipment", r#"{"name": "poolLight", "on": true}"#),
    ("key", r#"{"key": "menu"}"#),
];

async fn control_responses(app: &TestApp) -> Vec<u16> {
    let token = login(app).await;
    let mut statuses = vec![];
    for (control, body) in CONTROLS {
        statuses.push(post(app, &token, control, serde_json::from_str(body).unwrap()).await);
    }
    statuses
}

#[tokio::test]
async fn controls_are_refused_unless_asked_for() {
    let app = spawn_app_with(&build_mock_gpio(), |settings| {
        settings.hydro.pool_controller.enabled = true;
    })
    .await;

    assert_eq!(get_status(&app).await["canControl"], false);
    assert_eq!(control_responses(&app).await, [409, 409, 409]);
}

#[tokio::test]
async fn controls_need_contact_with_the_controller() {
    let app = spawn_app_with(&build_mock_gpio(), |settings| {
        settings.hydro.pool_controller.enabled = true;
        settings.hydro.pool_controller.read_only = false;
        settings.hydro.pool_controller.port = Some("/dev/does-not-exist".into());
    })
    .await;

    assert_eq!(get_status(&app).await["canControl"], true);
    assert_eq!(control_responses(&app).await, [503, 503, 503]);
}

#[tokio::test]
async fn controls_reject_bad_requests() {
    let app = spawn_app(&build_mock_gpio()).await;
    let token = login(&app).await;

    assert_eq!(
        post(&app, &token, "mode", json!({"mode": "spillover"})).await,
        400
    );
    // Never offered: it can turn off freeze protection.
    assert_eq!(
        post(&app, &token, "key", json!({"key": "service"})).await,
        400
    );

    for (control, body) in CONTROLS {
        let body = serde_json::from_str(body).unwrap();
        assert_eq!(post(&app, "bad", control, body).await, 401);
    }
    let heat = json!({"enabled": true, "poolF": 80, "spaF": 100});
    assert_eq!(post(&app, "bad", "heat", heat).await, 401);
    let ready = json!({"at": "2030-01-01T00:00:00Z", "spaF": 100});
    assert_eq!(post(&app, "bad", "ready", ready).await, 401);
    assert_eq!(app.get_pool_history("bad", 24).await.status(), 401);
}

async fn app_with_thermostat(dry_run: bool) -> TestApp {
    spawn_app_with(&build_mock_gpio(), |settings| {
        settings.hydro.pool_controller.enabled = true;
        settings.hydro.pool_controller.read_only = false;
        settings.hydro.thermostat.enabled = true;
        settings.hydro.thermostat.dry_run = dry_run;
    })
    .await
}

#[tokio::test]
async fn sets_heat_targets_within_the_limits() {
    let app = app_with_thermostat(false).await;
    let token = login(&app).await;
    assert_eq!(get_status(&app).await["heat"]["enabled"], false);

    let too_hot = json!({"enabled": true, "poolF": 80, "spaF": 105});
    assert_eq!(post(&app, &token, "heat", too_hot).await, 400);
    let fine = json!({"enabled": true, "poolF": 80, "spaF": 101});
    assert_eq!(post(&app, &token, "heat", fine).await, 200);

    let heat = &get_status(&app).await["heat"];
    assert_eq!(heat["enabled"], true);
    assert_eq!(heat["spaF"], 101.0);
    assert_eq!(heat["heating"], false);
}

#[tokio::test]
async fn heat_and_plans_need_the_thermostat() {
    let app = spawn_app(&build_mock_gpio()).await;
    let token = login(&app).await;
    let in_an_hour = chrono::Utc::now() + chrono::TimeDelta::hours(1);
    let ready = json!({"at": in_an_hour, "spaF": 100});

    let heat = json!({"enabled": true, "poolF": 80, "spaF": 100});
    assert_eq!(post(&app, &token, "heat", heat).await, 409);
    assert_eq!(post(&app, &token, "ready", ready.clone()).await, 409);

    // A dry run can't heat, so it can't promise a warm spa either.
    let app = app_with_thermostat(true).await;
    let token = login(&app).await;
    assert_eq!(get_status(&app).await["canPlan"], false);
    assert_eq!(post(&app, &token, "ready", ready).await, 409);
}

#[tokio::test]
async fn plans_and_cancels_a_warm_spa() {
    let app = app_with_thermostat(false).await;
    let token = login(&app).await;
    let at = chrono::Utc::now() + chrono::TimeDelta::hours(20);

    let ready = json!({"at": at, "spaF": 100});
    assert_eq!(post(&app, &token, "ready", ready).await, 200);
    assert_eq!(get_status(&app).await["ready"]["step"], "waiting");

    assert!(app.delete_pool_ready(&token).await.status().is_success());
    assert_eq!(get_status(&app).await["ready"], Value::Null);
}

#[tokio::test]
async fn the_thermostat_takes_over_the_heater_switch() {
    let app = app_with_thermostat(false).await;
    let token = login(&app).await;
    let heat = json!({"enabled": true, "poolF": 80, "spaF": 101});
    assert_eq!(post(&app, &token, "heat", heat).await, 200);

    let on = app.post_heater_on(token.clone()).await;
    assert_eq!(on.status(), 409);
    let off = app.post_heater_off(token).await;
    assert_eq!(off.status(), 200);
    assert_eq!(get_status(&app).await["heat"]["enabled"], false);
}

#[tokio::test]
async fn a_dry_run_leaves_the_heater_switch_alone() {
    let app = app_with_thermostat(true).await;
    let token = login(&app).await;
    let on = app.post_heater_on(token).await;
    assert_eq!(on.status(), 200);
}

#[tokio::test]
async fn keeps_a_history() {
    let app = spawn_app(&build_mock_gpio()).await;
    let token = login(&app).await;
    let now = chrono::Utc::now().naive_utc();
    let sample = |hours_ago, water_f| PoolSample {
        created_at: now - chrono::TimeDelta::hours(hours_ago),
        mode: Some("spa".into()),
        water_f: Some(water_f),
        air_f: None,
        pump_running: true,
        pump_speed: "low".into(),
        heater_on: water_f > 90.0,
    };
    for sample in [sample(50, 70.0), sample(3, 95.0), sample(2, 85.0)] {
        app.repo.create_pool_sample(sample).await.unwrap();
    }

    let history: Value = app.get_pool_history(&token, 24).await.json().await.unwrap();
    let points = history["points"].as_array().unwrap();
    assert_eq!(points.len(), 2);
    assert_eq!(points[0]["waterF"], 95.0);
    assert_eq!(history["heaterSecs"], 60);
    assert_eq!(app.get_pool_history(&token, 0).await.status(), 400);
    assert_eq!(app.get_pool_history(&token, 9999).await.status(), 400);

    let since = now - chrono::TimeDelta::days(9);
    let heating = app.repo.spa_heating_samples_since(since).await.unwrap();
    assert_eq!(heating.len(), 1);

    let old = now - chrono::TimeDelta::hours(40);
    assert_eq!(app.repo.delete_pool_samples_before(old).await.unwrap(), 1);
}
