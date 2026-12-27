use rpsump::test_fixtures::gpio::build_mock_gpio;
use serde_json::Value;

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
