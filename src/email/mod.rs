use serde::{Deserialize, Serialize};

use crate::config::MailerConfig;
use crate::repository::models::user::User;
pub mod sendinblue;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Email {
    to: Vec<Contact>,
    sender: Contact,
    subject: String,
    #[serde(rename = "htmlContent")]
    html_content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Contact {
    email: String,
    name: Option<String>,
}

impl User {
    #[tracing::instrument(name = "Send email verification", skip(self, mailer, server_url), fields(user_id = self.id))]
    pub async fn send_email_verification(
        self,
        mailer: MailerConfig,
        server_url: &str,
    ) -> Result<(), anyhow::Error> {
        sendinblue::send_email_verification(self, mailer, server_url).await
    }

    #[tracing::instrument(name = "Send password reset", skip(self, server_url, auth_token), fields(user_id = self.id))]
    pub async fn send_password_reset(
        self,
        mailer_url: &str,
        server_url: &str,
        auth_token: &str,
    ) -> Result<(), anyhow::Error> {
        sendinblue::send_password_reset(self, mailer_url, server_url, auth_token).await
    }
}

#[tracing::instrument(name = "Send invite", skip(mailer, token))]
pub async fn send_invite(
    invitee_email: &str,
    inviter_email: &str,
    token: &str,
    app_url: &str,
    mailer: &MailerConfig,
) -> Result<(), anyhow::Error> {
    sendinblue::send_invite(invitee_email, inviter_email, token, app_url, mailer).await
}

#[tracing::instrument(name = "Send pool alert", skip(mailer, message))]
pub async fn send_pool_alert(
    mailer: &MailerConfig,
    subject: &str,
    message: &str,
) -> Result<(), anyhow::Error> {
    sendinblue::send_pool_alert(mailer, subject, message).await
}

#[tracing::instrument(name = "Send error notification", skip(mailer))]
pub async fn send_error_notification(
    mailer: &MailerConfig,
    error_msg: &str,
) -> Result<(), anyhow::Error> {
    sendinblue::send_error_email(mailer, error_msg).await
}
