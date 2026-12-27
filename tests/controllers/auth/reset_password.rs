use chrono::{Duration, Utc};
use rpsump::test_fixtures::gpio::build_mock_gpio;
use rpsump::util::ApiResponse;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockGuard, ResponseTemplate};

use rpsump::repository::models::user::{User, UserFilter, UserUpdateFilter};

use super::{signup_params_with_invite, TEST_EMAIL};
use crate::common::test_app::{spawn_app, spawn_app_with, TestApp};
use crate::controllers::{
    auth::password_reset_params, email_link_from_mock_server, last_email_html,
    param_from_email_text,
};

const NEW_PASSWORD: &str = "new_%Password53";
const INVALID_NEW_PASSWORD: &str = "123";

#[tokio::test]
async fn reset_password_failed_invalid_token() {
    let (app, _params) = signup_and_request_password_reset().await;

    // Validate the reset password response
    let reset_response = app
        .post_password_reset(&password_reset_params(
            "wrong_token".into(),
            NEW_PASSWORD.into(),
        ))
        .await;

    assert!(reset_response.status().is_client_error());
    let reset_body: ApiResponse = reset_response.json().await.unwrap();
    assert!(reset_body.message == "Invalid token.");
}

#[tokio::test]
async fn reset_password_failed_invalid_password() {
    let (app, _params) = signup_and_request_password_reset().await;
    let token = get_token_from_email(&app).await;

    // Validate the reset password response
    let reset_response = app
        .post_password_reset(&password_reset_params(token, INVALID_NEW_PASSWORD.into()))
        .await;

    assert!(reset_response.status().is_client_error());
    let reset_body: ApiResponse = reset_response.json().await.unwrap();
    assert!(reset_body.message == "Validation error: Password is too short. [{}]");
}

#[tokio::test]
async fn reset_password_failed_token_expired() {
    let (app, params) = signup_and_request_password_reset().await;
    let token = get_token_from_email(&app).await;

    expire_token(&app, params["email"].as_str().unwrap()).await;

    // Validate the reset password response
    let reset_response = app
        .post_password_reset(&password_reset_params(token, NEW_PASSWORD.into()))
        .await;

    assert!(reset_response.status().is_client_error());
    let reset_body: ApiResponse = reset_response.json().await.unwrap();
    assert!(reset_body.message == "Token expired.");
}

#[tokio::test]
async fn reset_password_success() {
    let (app, params) = signup_and_request_password_reset().await;
    let token = get_token_from_email(&app).await;

    // Validate the reset password response
    let reset_response = app
        .post_password_reset(&password_reset_params(token, NEW_PASSWORD.into()))
        .await;

    assert!(reset_response.status().is_success());
    let reset_body: ApiResponse = reset_response.json().await.unwrap();
    assert!(reset_body.message == "Password reset successfully.");

    // Try to log in with the old password
    let stale_login_response = app.post_login(&params).await;
    assert!(stale_login_response.status().is_client_error());

    // Log in with the new password
    let mut new_login_params = serde_json::Map::new();
    new_login_params.insert("email".into(), params["email"].as_str().unwrap().into());
    new_login_params.insert("password".into(), NEW_PASSWORD.into());

    let new_login_response = app.post_login(&new_login_params).await;
    assert!(new_login_response.status().is_success());
}

#[tokio::test]
async fn reset_email_links_to_the_web_app() {
    let app = spawn_app_with(&build_mock_gpio(), |settings| {
        settings.server.public_app_url = "https://nimbus.test.local".into();
    })
    .await;
    let _mock_guard = mock_email_sends(&app, 1).await;

    let response = request_reset(&app, TEST_EMAIL).await;
    assert!(response.status().is_success());

    // The API's own /auth/reset_password is POST only, so a link there is dead.
    let link = email_link_from_mock_server(&app).await;
    let token = get_token_from_email(&app).await;
    assert_eq!(
        link,
        format!("https://nimbus.test.local/reset-password?token={token}")
    );
}

#[tokio::test]
async fn an_expired_token_is_replaced_by_a_new_request() {
    let app = spawn_app(&build_mock_gpio()).await;
    let _mock_guard = mock_email_sends(&app, 2).await;

    request_reset(&app, TEST_EMAIL).await;
    let expired_token = get_token_from_email(&app).await;
    expire_token(&app, TEST_EMAIL).await;

    let response = request_reset(&app, TEST_EMAIL).await;
    assert!(response.status().is_success());

    let new_token = get_token_from_email(&app).await;
    assert_ne!(new_token, expired_token);

    let old_link = app
        .post_password_reset(&password_reset_params(expired_token, NEW_PASSWORD.into()))
        .await;
    assert!(old_link.status().is_client_error());

    let new_link = app
        .post_password_reset(&password_reset_params(new_token, NEW_PASSWORD.into()))
        .await;
    assert!(new_link.status().is_success());
}

#[tokio::test]
async fn requesting_a_reset_does_not_reveal_whether_the_account_exists() {
    let app = spawn_app(&build_mock_gpio()).await;
    let _mock_guard = mock_email_sends(&app, 1).await;

    let known = request_reset(&app, TEST_EMAIL).await;
    let unknown = request_reset(&app, "nobody@test.local").await;

    assert_eq!(known.status(), unknown.status());
    let known: ApiResponse = known.json().await.unwrap();
    let unknown: ApiResponse = unknown.json().await.unwrap();
    assert_eq!(known.message, unknown.message);
}

async fn mock_email_sends(app: &TestApp, count: u64) -> MockGuard {
    Mock::given(path("/"))
        .and(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .named("Email sends.")
        .expect(count)
        .mount_as_scoped(&app.email_server)
        .await
}

async fn request_reset(app: &TestApp, email: &str) -> reqwest::Response {
    let mut params = serde_json::Map::new();
    params.insert("email".into(), email.into());
    app.post_request_password_reset(&params).await
}

/// Backdates the expiry of the reset token issued to `email`.
async fn expire_token(app: &TestApp, email: &str) {
    let filter = UserFilter {
        email: Some(email.to_string()),
        ..Default::default()
    };
    let user: User = app.repo.users(filter).await.unwrap().pop().unwrap();
    assert!(user.password_reset_token.is_some());

    app.repo
        .update_user(UserUpdateFilter {
            id: user.id,
            email: None,
            email_verification_token: None,
            email_verification_token_expires_at: None,
            password_hash: None,
            password_reset_token: Some(user.password_reset_token),
            password_reset_token_expires_at: Some(Utc::now().naive_utc() - Duration::days(1)),
        })
        .await
        .unwrap();
}

async fn signup_and_request_password_reset() -> (TestApp, serde_json::Map<String, serde_json::Value>)
{
    let app = spawn_app(&build_mock_gpio()).await;
    let params = signup_params_with_invite(&app, crate::controllers::auth::NEW_EMAIL).await;

    // Only the reset email is sent now: invited accounts are verified on
    // signup, so no verification mail goes out.
    let _mock_guard = mock_email_sends(&app, 1).await;

    // Signup
    let response = app.post_signup(&params).await;
    assert!(response.status().is_success());

    // Request a password reset
    let reset_password_response =
        request_reset(&app, params["email"].as_str().unwrap()).await;
    assert!(reset_password_response.status().is_success());

    (app, params)
}

async fn get_token_from_email(app: &TestApp) -> String {
    param_from_email_text(&last_email_html(app).await, "token")[0].clone()
}
