use anyhow::{anyhow, Error};
use chrono::Utc;

use crate::auth::token::Token;
use crate::config::MailerConfig;
use crate::email::{Contact, Email};
use crate::repository::models::user::User;
use crate::util::spawn_blocking_with_tracing;

pub async fn send_email_verification(
    user: User,
    mailer: MailerConfig,
    app_server_url: &str,
) -> Result<(), Error> {
    if user.email_verification_token.is_none() {
        return Err(anyhow!("User does not have an email verification token."));
    }

    if user.email_verification_token_expires_at.is_none() {
        return Err(anyhow!(
            "User does not have an email verification token expiry."
        ));
    }

    if user.email_verification_token_expires_at.unwrap() < Utc::now().naive_utc() {
        return Err(anyhow!("Token is expired."));
    }

    // TODO: refactor token creation
    let token: Token = Token {
        value: user.email_verification_token.unwrap(),
        user_id: user.id,
        expires_at: user.email_verification_token_expires_at.unwrap(),
    };

    let email = new_email_verification_email(&user.email, app_server_url, token);
    send(&mailer.auth_token, email, &mailer.server_url).await
}

/// `app_url` is the browser app's base URL (PUBLIC_APP_URL), not this API's
/// host: the recipient needs a page that can collect a password, which the API
/// does not serve.
pub async fn send_invite(
    invitee_email: &str,
    inviter_email: &str,
    token: &str,
    app_url: &str,
    mailer: &MailerConfig,
) -> Result<(), Error> {
    let email = new_invite_email(invitee_email, inviter_email, token, app_url);
    send(&mailer.auth_token, email, &mailer.server_url).await
}

/// `subject` and `message` go into the page as they are: never pass text that
/// came from outside the app.
pub async fn send_pool_alert(
    mailer: &MailerConfig,
    subject: &str,
    message: &str,
) -> Result<(), Error> {
    let mut email = new_error_email(&mailer.error_contact, message);
    email.subject = subject.to_string();
    email.html_content = format!(
        "<!DOCTYPE html><html><body><h1>{subject}</h1><p>{message}</p></body></html>"
    );

    send(&mailer.auth_token, email, &mailer.server_url).await
}

pub async fn send_error_email(mailer: &MailerConfig, error_msg: &str) -> Result<(), Error> {
    let email = new_error_email(&mailer.error_contact, error_msg);
    send(&mailer.auth_token, email, &mailer.server_url).await
}

/// `app_url` is the browser app's base URL (PUBLIC_APP_URL): the API only
/// accepts the new password as a POST, so the link has to open a page there.
pub async fn send_password_reset(
    user: User,
    mailer_url: &str,
    app_url: &str,
    auth_token: &str,
) -> Result<(), Error> {
    if user.password_reset_token.is_none() {
        return Err(anyhow!("User does not have a password reset token."));
    }

    let email =
        new_password_reset_email(&user.email, app_url, user.password_reset_token.unwrap())?;

    send(auth_token, email, mailer_url).await
}

async fn send(auth_token: &str, email: Email, mailer_url: &str) -> Result<(), Error> {
    let client = reqwest::Client::new();
    let auth_token_clone = auth_token.to_string();
    let mailer_clone = mailer_url.to_string();
    let body = serde_json::to_string(&email)?;

    let thread_response = spawn_blocking_with_tracing(move || {
        client
            .post(mailer_clone)
            .header("accept", "application/json")
            .header("api-key", auth_token_clone)
            .header("content-type", "application/json")
            .body(body)
            .send()
    })
    .await?;

    let response = match thread_response.await {
        Ok(response) => response,
        Err(e) => {
            tracing::error!(
                target = module_path!(),
                error = e.to_string(),
                "Failed to send email: {}",
                e
            );
            return Err(anyhow!(e));
        }
    };

    if response.status().is_success() {
        tracing::info!(target = module_path!(), "Email sent.");
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "Failed to send email. Status: {}, Details: {:?}",
            response.status(),
            response.text().await?
        ))
    }
}

fn new_email_verification_email(
    contact_email: &str,
    server_url: &str,
    verification_token: Token,
) -> Email {
    let link = format!(
        "{}/auth/verify_email?token={}",
        server_url, verification_token.value
    );

    Email {
        to: vec![Contact{ email: contact_email.to_string(), name: Some(contact_email.to_string())}],
        sender: Contact {
            name: Some("RPSump".to_string()),
            email: "robo@halyard.systems".to_string()
        },
        subject: "RPSump Email Verification".to_string(),
        html_content: format!("<!DOCTYPE html><html><body><h1>Verify your email</h1><p>Follow this link to verify your email:http://{}</p></body></html>", link),
    }
}

fn new_invite_email(
    invitee_email: &str,
    inviter_email: &str,
    token: &str,
    app_url: &str,
) -> Email {
    let link = format!("{}/signup?invite={}", app_url.trim_end_matches('/'), token);

    Email {
        to: vec![Contact {
            email: invitee_email.to_string(),
            name: None,
        }],
        sender: Contact {
            name: Some("RPSump".to_string()),
            email: "robo@halyard.systems".to_string(),
        },
        subject: "You have been invited to RPSump".to_string(),
        html_content: format!(
            "<!DOCTYPE html><html><body>\
             <h1>You have been invited to RPSump</h1>\
             <p>{} invited you to create an account.</p>\
             <p><a href=\"{}\">Accept the invitation</a></p>\
             <p>Or paste this link into your browser: {}</p>\
             <p>This invitation expires in 7 days and can only be used once, \
             with the address it was sent to.</p>\
             </body></html>",
            inviter_email, link, link
        ),
    }
}

fn new_error_email(contact_email: &str, error_msg: &str) -> Email {
    Email {
        to: vec![Contact {
            email: contact_email.to_string(),
            name: Some(contact_email.to_string()),
        }],
        sender: Contact {
            name: Some("RPSump".to_string()),
            email: "robo@halyard.systems".to_string(),
        },
        subject: "RPSump Error Report".to_string(),
        html_content: format!("<!DOCTYPE html><html><body><h1>RPSump Error Report</h1><p>An error occurred during RPSump operation:</p><p>{}</p></body></html>", error_msg)
    }
}

fn new_password_reset_email(
    contact_email: &str,
    app_url: &str,
    token: String,
) -> Result<Email, Error> {
    let link = format!(
        "{}/reset-password?token={}",
        app_url.trim_end_matches('/'),
        token
    );

    Ok(Email {
        to: vec![Contact {
            email: contact_email.to_string(),
            name: None,
        }],
        sender: Contact {
            name: Some("RPSump".to_string()),
            email: "robo@halyard.systems".to_string(),
        },
        subject: "RPSump Password Reset".to_string(),
        html_content: format!(
            "<!DOCTYPE html><html><body>\
             <h1>Reset your password</h1>\
             <p><a href=\"{}\">Choose a new password</a></p>\
             <p>Or paste this link into your browser: {}</p>\
             <p>This link expires in 1 hour and can only be used once.</p>\
             </body></html>",
            link, link
        ),
    })
}
