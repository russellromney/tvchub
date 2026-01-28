//! GitHub OAuth authentication

use crate::db::{Database, User};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect},
};
use oauth2::{
    basic::BasicClient, AuthUrl, ClientId, ClientSecret,
    CsrfToken, RedirectUrl, Scope, TokenUrl,
};
use rand::Rng;
use serde::Deserialize;
use std::sync::Arc;
use tower_cookies::{Cookie, Cookies};

/// Session cookie name
pub const SESSION_COOKIE: &str = "tvchub_session";

/// Session duration in days
const SESSION_DAYS: i64 = 30;

/// GitHub OAuth configuration
pub struct GitHubOAuth {
    client: BasicClient,
    client_id: String,
    client_secret: String,
    http_client: reqwest::Client,
}

impl GitHubOAuth {
    /// Create a new GitHub OAuth client
    pub fn new(client_id: &str, client_secret: &str, redirect_url: &str) -> Self {
        let client = BasicClient::new(
            ClientId::new(client_id.to_string()),
            Some(ClientSecret::new(client_secret.to_string())),
            AuthUrl::new("https://github.com/login/oauth/authorize".to_string()).unwrap(),
            Some(TokenUrl::new("https://github.com/login/oauth/access_token".to_string()).unwrap()),
        )
        .set_redirect_uri(RedirectUrl::new(redirect_url.to_string()).unwrap());

        GitHubOAuth {
            client,
            client_id: client_id.to_string(),
            client_secret: client_secret.to_string(),
            http_client: reqwest::Client::new(),
        }
    }

    /// Get the authorization URL
    pub fn authorize_url(&self) -> (String, CsrfToken) {
        let (auth_url, csrf_token) = self.client
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new("read:user".to_string()))
            .url();

        (auth_url.to_string(), csrf_token)
    }

    /// Exchange code for access token using direct HTTP request
    pub async fn exchange_code(&self, code: &str) -> Result<String, String> {
        // Use direct HTTP request to avoid http crate version conflicts
        let resp = self.http_client
            .post("https://github.com/login/oauth/access_token")
            .header("Accept", "application/json")
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("code", code),
            ])
            .send()
            .await
            .map_err(|e| format!("Token exchange failed: {}", e))?;

        if !resp.status().is_success() {
            return Err(format!("GitHub token endpoint error: {}", resp.status()));
        }

        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: String,
        }

        let token: TokenResponse = resp.json().await
            .map_err(|e| format!("Failed to parse token response: {}", e))?;

        Ok(token.access_token)
    }

    /// Get GitHub user info
    pub async fn get_user_info(&self, access_token: &str) -> Result<GitHubUser, String> {
        let resp = self.http_client
            .get("https://api.github.com/user")
            .header("Authorization", format!("Bearer {}", access_token))
            .header("User-Agent", "tvchub")
            .send()
            .await
            .map_err(|e| format!("Failed to get user info: {}", e))?;

        if !resp.status().is_success() {
            return Err(format!("GitHub API error: {}", resp.status()));
        }

        resp.json().await.map_err(|e| format!("Failed to parse user info: {}", e))
    }
}

#[derive(Debug, Deserialize)]
pub struct GitHubUser {
    pub id: i64,
    pub login: String,
    pub avatar_url: Option<String>,
}

/// Generate a random session token
pub fn generate_session_token() -> String {
    let mut rng = rand::thread_rng();
    let bytes: [u8; 32] = rng.gen();
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, &bytes)
}

/// Get expiry datetime string (30 days from now)
pub fn session_expiry() -> String {
    let now = chrono::Utc::now();
    let expiry = now + chrono::Duration::days(SESSION_DAYS);
    expiry.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Application state with OAuth
pub struct AppState {
    pub repos_dir: std::path::PathBuf,
    pub db: Arc<Database>,
    pub oauth: GitHubOAuth,
    pub base_url: String,
}

impl AppState {
    pub fn repo_path(&self, owner: &str, name: &str) -> std::path::PathBuf {
        self.repos_dir.join(owner).join(name).join(".tvc")
    }
}

/// Get current user from session cookie
pub async fn get_current_user(
    cookies: &Cookies,
    db: &Database,
) -> Option<User> {
    let cookie = cookies.get(SESSION_COOKIE)?;
    let (_, user) = db.get_session(cookie.value()).ok()??;
    Some(user)
}

// ============ Auth Handlers ============

/// Start GitHub OAuth flow
pub async fn login(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let (auth_url, _csrf) = state.oauth.authorize_url();
    // TODO: Store CSRF token in cookie for validation
    Redirect::to(&auth_url)
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: String,
    #[allow(dead_code)]
    state: Option<String>,
}

/// GitHub OAuth callback
pub async fn callback(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
    Query(query): Query<CallbackQuery>,
) -> impl IntoResponse {
    // Exchange code for token
    let access_token = match state.oauth.exchange_code(&query.code).await {
        Ok(token) => token,
        Err(e) => return (StatusCode::BAD_REQUEST, format!("OAuth error: {}", e)).into_response(),
    };

    // Get user info from GitHub
    let github_user = match state.oauth.get_user_info(&access_token).await {
        Ok(user) => user,
        Err(e) => return (StatusCode::BAD_REQUEST, format!("Failed to get user: {}", e)).into_response(),
    };

    // Create/update user in database
    let user_id = match state.db.upsert_user(
        github_user.id,
        &github_user.login,
        github_user.avatar_url.as_deref(),
    ) {
        Ok(id) => id,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("DB error: {}", e)).into_response(),
    };

    // Create session
    let session_token = generate_session_token();
    let expires_at = session_expiry();

    if let Err(e) = state.db.create_session(&session_token, user_id, &expires_at) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("Session error: {}", e)).into_response();
    }

    // Set session cookie
    let cookie = Cookie::build((SESSION_COOKIE, session_token))
        .path("/")
        .http_only(true)
        .max_age(time::Duration::days(SESSION_DAYS))
        .build();
    cookies.add(cookie);

    Redirect::to("/").into_response()
}

/// Logout
pub async fn logout(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
) -> impl IntoResponse {
    if let Some(cookie) = cookies.get(SESSION_COOKIE) {
        let _ = state.db.delete_session(cookie.value());
    }

    // Remove cookie
    cookies.remove(Cookie::build(SESSION_COOKIE).path("/").build());

    Redirect::to("/")
}
