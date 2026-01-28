mod auth;
mod db;

use auth::{AppState, get_current_user};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use askama::Template;
use db::{User, MAX_FILE_SIZE};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tower_cookies::{CookieManagerLayer, Cookies};
use tvc::{Commit, Tree, decompress_object, decompress_object_bytes, get_head, init_repo};

// ============ Templates ============

#[derive(Template)]
#[template(path = "index.html")]
struct IndexTemplate {
    repos: Vec<RepoInfo>,
    user: Option<UserInfo>,
}

#[derive(Clone)]
struct RepoInfo {
    owner: String,
    name: String,
    description: String,
    updated_at: String,
}

#[derive(Clone)]
struct UserInfo {
    username: String,
    avatar_url: String,
}

impl From<User> for UserInfo {
    fn from(u: User) -> Self {
        UserInfo {
            username: u.username,
            avatar_url: u.avatar_url.unwrap_or_default(),
        }
    }
}

#[derive(Template)]
#[template(path = "repo.html")]
struct RepoTemplate {
    owner: String,
    name: String,
    clone_url: String,
    commit: Option<CommitInfo>,
    tree: Vec<TreeEntry>,
    description: String,
    user: Option<UserInfo>,
    is_owner: bool,
}

#[derive(Template)]
#[template(path = "commits.html")]
struct CommitsTemplate {
    owner: String,
    name: String,
    commits: Vec<CommitInfo>,
    user: Option<UserInfo>,
}

#[derive(Template)]
#[template(path = "blob.html")]
struct BlobTemplate {
    owner: String,
    name: String,
    filename: String,
    content: String,
    is_binary: bool,
    user: Option<UserInfo>,
}

#[derive(Template)]
#[template(path = "new.html")]
struct NewRepoTemplate {
    user: Option<UserInfo>,
}

#[derive(Clone)]
struct CommitInfo {
    hash: String,
    short_hash: String,
    author: String,
    message: String,
}

#[derive(Clone)]
struct TreeEntry {
    name: String,
    hash: String,
    is_dir: bool,
}

// ============ Handlers ============

/// Homepage - list all repositories
async fn index(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
) -> impl IntoResponse {
    let user = get_current_user(&cookies, &state.db).await.map(UserInfo::from);

    let repos = state.db.list_repos()
        .map(|repos| {
            repos.into_iter().map(|r| RepoInfo {
                owner: r.owner_username,
                name: r.name,
                description: r.description.unwrap_or_default(),
                updated_at: r.updated_at.unwrap_or(r.created_at),
            }).collect()
        })
        .unwrap_or_default();

    IndexTemplate { repos, user }
}

/// New repository form (requires auth)
async fn new_repo_form(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
) -> impl IntoResponse {
    let user = get_current_user(&cookies, &state.db).await;

    if user.is_none() {
        return axum::response::Redirect::to("/login").into_response();
    }

    NewRepoTemplate { user: user.map(UserInfo::from) }.into_response()
}

/// Create a new repository (requires auth)
async fn create_repo(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
    axum::Form(form): axum::Form<CreateRepoForm>,
) -> impl IntoResponse {
    let user = match get_current_user(&cookies, &state.db).await {
        Some(u) => u,
        None => return axum::response::Redirect::to("/login").into_response(),
    };

    // Check if repo already exists
    if state.db.repo_exists(&user.username, &form.name).unwrap_or(false) {
        return (StatusCode::CONFLICT, "Repository already exists").into_response();
    }

    // Create filesystem structure: repos/{owner}/{name}/.tvc
    let repo_path = state.repos_dir.join(&user.username).join(&form.name);
    if let Err(e) = init_repo(&repo_path) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response();
    }

    // Create DB record
    if let Err(e) = state.db.create_repo(&form.name, user.id) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("DB Error: {}", e)).into_response();
    }

    axum::response::Redirect::to(&format!("/{}/{}", user.username, form.name)).into_response()
}

#[derive(serde::Deserialize)]
struct CreateRepoForm {
    name: String,
}

/// View a repository
async fn view_repo(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let user = get_current_user(&cookies, &state.db).await;
    let user_info = user.as_ref().map(|u| UserInfo::from(u.clone()));

    // Get repo from DB
    let repo = match state.db.get_repo(&owner, &name) {
        Ok(Some(r)) => r,
        Ok(None) => return (StatusCode::NOT_FOUND, "Repository not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("DB Error: {}", e)).into_response(),
    };

    let is_owner = user.as_ref().map(|u| u.id == repo.owner_id).unwrap_or(false);
    let tvc_path = state.repo_path(&owner, &name);

    if !tvc_path.exists() {
        return (StatusCode::NOT_FOUND, "Repository files not found").into_response();
    }

    let head = match get_head(&tvc_path) {
        Ok(Some(h)) => h,
        Ok(None) => {
            return RepoTemplate {
                owner: owner.clone(),
                name: name.clone(),
                clone_url: format!("{}/{}/{}", state.base_url, owner, name),
                commit: None,
                tree: vec![],
                description: repo.description.unwrap_or_default(),
                user: user_info,
                is_owner,
            }
            .into_response();
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response(),
    };

    let commit_info = match load_commit_info(&tvc_path, &head) {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response(),
    };

    let tree = match load_tree_entries(&tvc_path, &commit_info.hash) {
        Ok(t) => t,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response(),
    };

    RepoTemplate {
        owner: owner.clone(),
        name: name.clone(),
        clone_url: format!("{}/{}/{}", state.base_url, owner, name),
        commit: Some(commit_info),
        tree,
        description: repo.description.unwrap_or_default(),
        user: user_info,
        is_owner,
    }
    .into_response()
}

/// View a tree at a specific hash
async fn view_tree(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
    Path((owner, name, hash)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let user = get_current_user(&cookies, &state.db).await.map(UserInfo::from);
    let tvc_path = state.repo_path(&owner, &name);

    if !tvc_path.exists() {
        return (StatusCode::NOT_FOUND, "Repository not found").into_response();
    }

    let repo = state.db.get_repo(&owner, &name).ok().flatten();
    let description = repo.as_ref().and_then(|r| r.description.clone()).unwrap_or_default();
    let is_owner = false; // Simplified for tree view

    let content = match decompress_object(&tvc_path, &hash) {
        Ok(c) => c,
        Err(e) => return (StatusCode::NOT_FOUND, format!("Object not found: {}", e)).into_response(),
    };

    if content.starts_with("tree ") {
        let tree = match Tree::parse(&content) {
            Ok(t) => t,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response(),
        };

        let entries: Vec<TreeEntry> = tree
            .trees
            .iter()
            .map(|(n, _)| TreeEntry { name: n.clone(), hash: "".into(), is_dir: true })
            .chain(tree.blobs.iter().map(|(n, h)| TreeEntry { name: n.clone(), hash: h.clone(), is_dir: false }))
            .collect();

        RepoTemplate {
            owner: owner.clone(),
            name: name.clone(),
            clone_url: format!("{}/{}/{}", state.base_url, owner, name),
            commit: None,
            tree: entries,
            description,
            user,
            is_owner,
        }
        .into_response()
    } else if content.starts_with("commit ") {
        let commit = match Commit::parse(&content) {
            Ok(c) => c,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response(),
        };

        let tree_content = match decompress_object(&tvc_path, &commit.tree) {
            Ok(c) => c,
            Err(e) => return (StatusCode::NOT_FOUND, format!("Tree not found: {}", e)).into_response(),
        };

        let tree = match Tree::parse(&tree_content) {
            Ok(t) => t,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response(),
        };

        let entries: Vec<TreeEntry> = tree
            .trees
            .iter()
            .map(|(n, _)| TreeEntry { name: n.clone(), hash: "".into(), is_dir: true })
            .chain(tree.blobs.iter().map(|(n, h)| TreeEntry { name: n.clone(), hash: h.clone(), is_dir: false }))
            .collect();

        let commit_info = CommitInfo {
            hash: hash.clone(),
            short_hash: hash.chars().take(8).collect(),
            author: commit.author,
            message: commit.message,
        };

        RepoTemplate {
            owner: owner.clone(),
            name: name.clone(),
            clone_url: format!("{}/{}/{}", state.base_url, owner, name),
            commit: Some(commit_info),
            tree: entries,
            description,
            user,
            is_owner,
        }
        .into_response()
    } else {
        (StatusCode::BAD_REQUEST, "Unknown object type").into_response()
    }
}

/// View a blob
async fn view_blob(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
    Path((owner, name, hash)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let user = get_current_user(&cookies, &state.db).await.map(UserInfo::from);
    let tvc_path = state.repo_path(&owner, &name);

    if !tvc_path.exists() {
        return (StatusCode::NOT_FOUND, "Repository not found").into_response();
    }

    let content = match decompress_object_bytes(&tvc_path, &hash) {
        Ok(c) => c,
        Err(e) => return (StatusCode::NOT_FOUND, format!("Object not found: {}", e)).into_response(),
    };

    let (text, is_binary) = match String::from_utf8(content.clone()) {
        Ok(s) => (s, false),
        Err(_) => (format!("Binary file ({} bytes)", content.len()), true),
    };

    BlobTemplate {
        owner,
        name,
        filename: hash.chars().take(8).collect::<String>() + "...",
        content: text,
        is_binary,
        user,
    }
    .into_response()
}

/// View commits
async fn view_commits(
    State(state): State<Arc<AppState>>,
    cookies: Cookies,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let user = get_current_user(&cookies, &state.db).await.map(UserInfo::from);
    let tvc_path = state.repo_path(&owner, &name);

    if !tvc_path.exists() {
        return (StatusCode::NOT_FOUND, "Repository not found").into_response();
    }

    let head = match get_head(&tvc_path) {
        Ok(Some(h)) => h,
        Ok(None) => return CommitsTemplate { owner, name, commits: vec![], user }.into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("Error: {}", e)).into_response(),
    };

    let mut commits = Vec::new();
    let mut current = head;

    while !current.is_empty() {
        match load_commit_info(&tvc_path, &current) {
            Ok(info) => {
                let parent = match decompress_object(&tvc_path, &current) {
                    Ok(content) => Commit::parse(&content).map(|c| c.parent).unwrap_or_default(),
                    Err(_) => String::new(),
                };
                commits.push(info);
                current = parent;
            }
            Err(_) => break,
        }
    }

    CommitsTemplate { owner, name, commits, user }.into_response()
}

// ============ API Routes ============

async fn get_head_api(
    State(state): State<Arc<AppState>>,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let tvc_path = state.repo_path(&owner, &name);
    match get_head(&tvc_path) {
        Ok(Some(h)) => (StatusCode::OK, h),
        Ok(None) => (StatusCode::OK, String::new()),
        Err(_) => (StatusCode::NOT_FOUND, String::new()),
    }
}

async fn put_head_api(
    State(state): State<Arc<AppState>>,
    Path((owner, name)): Path<(String, String)>,
    body: String,
) -> impl IntoResponse {
    let tvc_path = state.repo_path(&owner, &name);

    if !tvc_path.exists() {
        return StatusCode::NOT_FOUND;
    }

    if let Err(_) = tvc::set_head(&tvc_path, &body) {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }

    let _ = state.db.update_head(&owner, &name, &body);

    if let Ok(content) = decompress_object(&tvc_path, &body) {
        if let Ok(commit) = Commit::parse(&content) {
            let _ = state.db.record_commit(&owner, &name, &body, &commit.author, &commit.message);
        }
    }

    StatusCode::OK
}

async fn get_object(
    State(state): State<Arc<AppState>>,
    Path((owner, name, hash)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let tvc_path = state.repo_path(&owner, &name);
    let object_path = tvc_path.join("objects").join(&hash);

    match fs::read(&object_path) {
        Ok(content) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(content))
            .unwrap(),
        Err(_) => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap(),
    }
}

async fn put_object(
    State(state): State<Arc<AppState>>,
    Path((owner, name, hash)): Path<(String, String, String)>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    if body.len() > MAX_FILE_SIZE {
        return (StatusCode::PAYLOAD_TOO_LARGE, format!("Max size: {} bytes", MAX_FILE_SIZE)).into_response();
    }

    let tvc_path = state.repo_path(&owner, &name);
    let objects_dir = tvc_path.join("objects");

    if !objects_dir.exists() {
        return StatusCode::NOT_FOUND.into_response();
    }

    match fs::write(objects_dir.join(&hash), &body) {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn head_object(
    State(state): State<Arc<AppState>>,
    Path((owner, name, hash)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let tvc_path = state.repo_path(&owner, &name);
    if tvc_path.join("objects").join(&hash).exists() {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

// ============ Helpers ============

fn load_commit_info(tvc_path: &std::path::Path, hash: &str) -> Result<CommitInfo, tvc::TvcError> {
    let content = decompress_object(tvc_path, hash)?;
    let commit = Commit::parse(&content)?;
    Ok(CommitInfo {
        hash: hash.to_string(),
        short_hash: hash.chars().take(8).collect(),
        author: commit.author,
        message: commit.message,
    })
}

fn load_tree_entries(tvc_path: &std::path::Path, commit_hash: &str) -> Result<Vec<TreeEntry>, tvc::TvcError> {
    let content = decompress_object(tvc_path, commit_hash)?;
    let commit = Commit::parse(&content)?;
    let tree_content = decompress_object(tvc_path, &commit.tree)?;
    let tree = Tree::parse(&tree_content)?;

    let mut entries: Vec<TreeEntry> = tree.trees.iter()
        .map(|(n, _)| TreeEntry { name: n.clone(), hash: String::new(), is_dir: true })
        .collect();

    entries.extend(tree.blobs.iter().map(|(n, h)| TreeEntry { name: n.clone(), hash: h.clone(), is_dir: false }));
    entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.cmp(&b.name),
    });

    Ok(entries)
}

// ============ Main ============

#[tokio::main]
async fn main() {
    // Read config from environment
    let github_client_id = std::env::var("GITHUB_CLIENT_ID")
        .expect("GITHUB_CLIENT_ID must be set");
    let github_client_secret = std::env::var("GITHUB_CLIENT_SECRET")
        .expect("GITHUB_CLIENT_SECRET must be set");
    let base_url = std::env::var("BASE_URL")
        .unwrap_or_else(|_| "http://localhost:3000".to_string());

    let repos_dir = PathBuf::from(
        std::env::var("REPOS_DIR").unwrap_or_else(|_| "../repos".to_string())
    );
    fs::create_dir_all(&repos_dir).expect("Failed to create repos directory");

    let db_path = repos_dir.join("tvchub.db");
    let db = db::open_database(&db_path);
    println!("Database: {}", db_path.display());

    let oauth = auth::GitHubOAuth::new(
        &github_client_id,
        &github_client_secret,
        &format!("{}/oauth/github/callback", base_url),
    );

    let state = Arc::new(AppState { repos_dir, db, oauth, base_url: base_url.clone() });

    let app = Router::new()
        // Auth routes
        .route("/login", get(auth::login))
        .route("/oauth/github/callback", get(auth::callback))
        .route("/logout", get(auth::logout))
        // Web UI routes
        .route("/", get(index))
        .route("/new", get(new_repo_form).post(create_repo))
        .route("/:owner/:name", get(view_repo))
        .route("/:owner/:name/commits", get(view_commits))
        .route("/:owner/:name/tree/:hash", get(view_tree))
        .route("/:owner/:name/blob/:hash", get(view_blob))
        // API routes
        .route("/:owner/:name/HEAD", get(get_head_api).put(put_head_api))
        .route("/:owner/:name/objects/:hash", get(get_object).put(put_object).head(head_object))
        .layer(CookieManagerLayer::new())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000")
        .await
        .expect("Failed to bind to port 3000");

    println!("tvchub server running at {}", base_url);
    println!("Max file size: {} MB", MAX_FILE_SIZE / 1024 / 1024);

    axum::serve(listener, app).await.expect("Server error");
}
