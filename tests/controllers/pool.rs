use rpsump::test_fixtures::gpio::build_mock_gpio;
use serde_json::{json, Value};

use crate::common::test_app::{spawn_app, spawn_app_with, TestApp};
use crate::controllers::user_params;

async fn get_status(app: &TestApp) -> Value {
    let login: Value = app.post_login(&user_params()).await.json().await.unwrap();
    let token = login["token"].as_str().unwrap().to_string();

    let response = app.get_pool_status(token).await;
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

async fn control_responses(app: &TestApp) -> Vec<u16> {
    let login: Value = app.post_login(&user_params()).await.json().await.unwrap();
    let token = login["token"].as_str().unwrap();

    let mode = app.post_pool(token, "mode", json!({"mode": "spa"})).await;
    let light = app.post_pool(token, "light", json!({"on": true})).await;
    vec![mode.status().as_u16(), light.status().as_u16()]
}

#[tokio::test]
async fn controls_are_refused_unless_asked_for() {
    let app = spawn_app_with(&build_mock_gpio(), |settings| {
        settings.hydro.pool_controller.enabled = true;
    })
    .await;

    assert_eq!(get_status(&app).await["canControl"], false);
    assert_eq!(control_responses(&app).await, [409, 409]);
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
    assert_eq!(control_responses(&app).await, [503, 503]);
}

#[tokio::test]
async fn controls_reject_bad_requests() {
    let app = spawn_app(&build_mock_gpio()).await;
    let login: Value = app.post_login(&user_params()).await.json().await.unwrap();
    let token = login["token"].as_str().unwrap();

    let spillover = json!({"mode": "spillover"});
    assert_eq!(app.post_pool(token, "mode", spillover).await.status(), 400);

    for (control, body) in [("mode", json!({"mode": "spa"})), ("light", json!({"on": true}))] {
        assert_eq!(app.post_pool("bad", control, body).await.status(), 401);
    }
}
