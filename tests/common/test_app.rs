use std::env;
use std::fs::{self, File};
use std::path::PathBuf;

use chrono::Utc;
use diesel::r2d2::{ConnectionManager, Pool};
use diesel::sql_types::Text;
use diesel::{RunQueryDsl, SqliteConnection};
use diesel_migrations::{embed_migrations, EmbeddedMigrations, MigrationHarness};
use once_cell::sync::Lazy;

use rpsump::auth::password::Password;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::OnceCell;
use wiremock::MockServer;

use rpsump::application::Application;
use rpsump::config::Settings;
use rpsump::hydro::gpio::Gpio;
use rpsump::repository::{self, Repo};

use crate::auth::authenticated_user::create_auth_header;
use crate::controllers::auth::{TEST_EMAIL, TEST_PASSWORD};

const DB_TEMPLATE_FILE: &str = "rpsump_test.db";
const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");

pub struct TestApp {
    pub address: String,
    pub port: u16,
    pub repo: Repo,
    #[allow(unused)]
    repo_temp_dir: TempDir,
    pub email_server: MockServer,
    pub api_client: reqwest::Client,
}

static MIGRATED_DB_TEMPLATE: Lazy<OnceCell<(PathBuf, TempDir)>> = Lazy::new(OnceCell::new);

// Call this function at the start of your program or before you need MIGRATED_DB_TEMPLATE
async fn initialize_db_template() -> (PathBuf, TempDir) {
    // Create a file for the database
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join(DB_TEMPLATE_FILE);

    let manager = ConnectionManager::<SqliteConnection>::new(db_path.to_str().unwrap());
    let pool = Pool::new(manager).unwrap();
    let mut conn = pool.get().unwrap();

    let _ = diesel::sql_query("PRAGMA journal_mode=WAL;").execute(&mut conn);
    let _ = diesel::sql_query("PRAGMA busy_timeout=5000;").execute(&mut conn);

    let password = Password::new(TEST_PASSWORD.into()).hash().unwrap();

    let _ = conn.run_pending_migrations(MIGRATIONS).unwrap();
    drop(conn);

    let mut conn = pool.get().unwrap();
    let _test_user = diesel::sql_query(
        "INSERT INTO user (email, password_hash, email_verified_at) VALUES (?, ?, ?)",
    )
    .bind::<Text, _>(TEST_EMAIL)
    .bind::<Text, _>(password)
    .bind::<Text, _>(Utc::now().naive_utc().to_string())
    .execute(&mut conn);

    drop(conn);

    // Return the path to the migrated template database
    // TODO: check if temp_dir lifetime is needed
    (db_path, temp_dir)
}

pub async fn migrated_pathbuf() -> (PathBuf, TempDir) {
    let test_db_dir = TempDir::new().unwrap();

    // Create new file for the test app database
    let test_db_path = test_db_dir.path().join(DB_TEMPLATE_FILE);

    // Get the PathBuf from the OnceCell
    let (template_path, _temp_dir) = MIGRATED_DB_TEMPLATE
        .get_or_init(initialize_db_template)
        .await;

    // Create a new file at template_path
    File::create(&test_db_path).expect("Failed to create template file");

    // Copy the migrated template database to the new file
    fs::copy(template_path, &test_db_path).expect("Failed to copy template database");

    (test_db_path, test_db_dir)
}

impl TestApp {
    pub async fn delete_garden_schedule(&self, token: String, id: i32) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .delete(&format!("{}/garden/schedule/{}", &self.address, id))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_email_verification(&self, token: String) -> reqwest::Response {
        self.api_client
            .get(&format!(
                "{}/auth/verify_email?token={}",
                &self.address, token
            ))
            .send()
            .await
            .unwrap()
    }

    pub async fn get_info(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/info", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_garden_events(&self, token: String) -> reqwest::Response {
        self.get_garden_events_with_query(token, "").await
    }

    pub async fn get_garden_events_with_query(
        &self,
        token: String,
        query: &str,
    ) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/garden/event{}", &self.address, query))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_garden_report(&self, token: String, query: &str) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/garden/report{}", &self.address, query))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_garden_schedule(&self, token: String, id: i32) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/garden/schedule/{}", &self.address, id))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_garden_schedules(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/garden/schedule", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_garden_status(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/garden/status", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_pool_status(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/pool/status", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_pool_history(&self, token: &str, hours: i64) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(token);

        self.api_client
            .get(&format!("{}/pool/history?hours={hours}", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn delete_pool_ready(&self, token: &str) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(token);

        self.api_client
            .delete(&format!("{}/pool/ready", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_sump_event(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .get(&format!("{}/sump_event", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn patch_garden_schedule(
        &self,
        token: String,
        id: i32,
        body: Value,
    ) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .patch(&format!("{}/garden/schedule/{}", &self.address, id))
            .header(header_name, header_value)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_heater_off(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .post(&format!("{}/heater", &self.address))
            .header(header_name, header_value)
            .json(&json!({"switch": "off"}))
            .send()
            .await
            .unwrap()
    }

    pub async fn post_heater_on(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .post(&format!("{}/heater", &self.address))
            .header(header_name, header_value)
            .json(&json!({"switch": "on"}))
            .send()
            .await
            .unwrap()
    }

    pub async fn post_garden_schedule(&self, token: String, body: Value) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .post(&format!("{}/garden/schedule", &self.address))
            .header(header_name, header_value)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_garden_run(&self, token: String, body: Value) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .post(&format!("{}/garden/run", &self.address))
            .header(header_name, header_value)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_garden_stop(&self, token: String) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .post(&format!("{}/garden/stop", &self.address))
            .header(header_name, header_value)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_login<Body>(&self, body: &Body) -> reqwest::Response
    where
        Body: serde::Serialize,
    {
        self.api_client
            .post(&format!("{}/auth/login", &self.address))
            .json(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_password_reset<Body>(&self, body: &Body) -> reqwest::Response
    where
        Body: serde::Serialize,
    {
        self.api_client
            .post(&format!("{}/auth/reset_password?token", &self.address))
            .json(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_pool(&self, token: &str, control: &str, body: Value) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(token);
        self.api_client
            .post(&format!("{}/pool/{}", &self.address, control))
            .header(header_name, header_value)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_pool_pump(&self, token: String, body: Value) -> reqwest::Response {
        let (header_name, header_value) = create_auth_header(&token);
        self.api_client
            .post(&format!("{}/pool_pump", &self.address))
            .header(header_name, header_value)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_request_password_reset<Body>(&self, body: &Body) -> reqwest::Response
    where
        Body: serde::Serialize,
    {
        self.api_client
            .post(&format!("{}/auth/request_password_reset", &self.address))
            .json(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_invite<Body>(&self, token: String, body: &Body) -> reqwest::Response
    where
        Body: serde::Serialize,
    {
        let (header_name, header_value) = create_auth_header(&token);

        self.api_client
            .post(&format!("{}/auth/invite", &self.address))
            .header(header_name, header_value)
            .json(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_invite_unauthenticated<Body>(&self, body: &Body) -> reqwest::Response
    where
        Body: serde::Serialize,
    {
        self.api_client
            .post(&format!("{}/auth/invite", &self.address))
            .json(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_signup<Body>(&self, body: &Body) -> reqwest::Response
    where
        Body: serde::Serialize,
    {
        let result = self
            .api_client
            .post(&format!("{}/auth/signup", &self.address))
            .json(body)
            .send()
            .await
            .unwrap();

        result
    }
}

pub async fn spawn_app(gpio: &dyn Gpio) -> TestApp {
    spawn_app_with(gpio, |_| {}).await
}

/// Like `spawn_app`, with a chance to change the settings first.
pub async fn spawn_app_with(gpio: &dyn Gpio, configure: impl FnOnce(&mut Settings)) -> TestApp {
    // TODO: move this to a settings input
    env::set_var("RPSUMP_TEST", "true");

    let email_server = MockServer::start().await;
    let mut settings = Settings::new();
    settings.database_path = "".into();
    settings.server.port = 0;
    settings.mailer.server_url = email_server.uri();
    configure(&mut settings);

    let (test_repo, temp_dir) = migrated_pathbuf().await;

    let repo = repository::implementation(Some(test_repo.to_str().unwrap().to_string()))
        .await
        .expect("Could not create repository.");

    let application = Application::build(settings.clone(), gpio, repo);
    let port = application.port();

    let _ = tokio::spawn(application.run_until_stopped());

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let test_app = TestApp {
        address: format!("http://localhost:{}", port),
        port,
        repo,
        email_server,
        repo_temp_dir: temp_dir,
        api_client: client,
    };

    test_app
}
