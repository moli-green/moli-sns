use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{DefaultBodyLimit, Multipart, Path, State, WebSocketUpgrade};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;

use moli_core::protocol::ReactionKind;
use crate::veilid_node::MoliNode;

const INDEX_HTML: &str = include_str!("../static/index.html");

pub fn router(node: Arc<MoliNode>) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/api/status", get(status_handler))
        .route("/api/profile", post(update_profile_handler))
        .route("/api/posts", get(list_posts_handler).post(create_post_handler))
        .route("/api/favorites", get(list_favorites_handler))
        .route("/api/favorite", post(toggle_favorite_handler))
        .route("/api/images/{filename}", get(serve_image_handler))
        .route("/api/fetch_post", post(fetch_post_handler))
        .route("/api/fetch_timeline", post(fetch_timeline_handler))
        .route("/api/follow", post(follow_handler))
        .route("/api/unfollow", post(unfollow_handler))
        .route("/api/refresh_home", post(refresh_home_handler))
        .route("/api/react", post(react_handler))
        .route("/api/refresh_reactions", post(refresh_reactions_handler))
        .route("/ws", get(ws_handler))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .with_state(node)
}

async fn index_handler() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn status_handler(State(node): State<Arc<MoliNode>>) -> impl IntoResponse {
    Json(node.status().await)
}

async fn update_profile_handler(
    State(node): State<Arc<MoliNode>>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let mut author_name = String::new();
    let mut bio = String::new();
    let mut avatar_bytes: Option<Vec<u8>> = None;
    let mut clear_avatar = false;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "author_name" => {
                author_name = field
                    .text()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            }
            "bio" => {
                bio = field
                    .text()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            }
            "clear_avatar" => {
                let val = field
                    .text()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                clear_avatar = val == "true" || val == "1";
            }
            "avatar" => {
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                if !bytes.is_empty() {
                    avatar_bytes = Some(bytes.to_vec());
                }
            }
            _ => {}
        }
    }

    let status = node
        .update_profile(author_name, bio, avatar_bytes, clear_avatar)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(status))
}

async fn list_posts_handler(State(node): State<Arc<MoliNode>>) -> impl IntoResponse {
    Json(node.list_posts().await)
}

async fn list_favorites_handler(State(node): State<Arc<MoliNode>>) -> impl IntoResponse {
    Json(node.list_favorites().await)
}

async fn toggle_favorite_handler(
    State(node): State<Arc<MoliNode>>,
    Json(req): Json<FetchKeyReq>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let favs = node
        .toggle_favorite(&req.key)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(favs))
}

async fn serve_image_handler(
    State(node): State<Arc<MoliNode>>,
    Path(filename): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let bytes = node
        .read_cached_image(&filename)
        .await
        .map_err(|e| (StatusCode::NOT_FOUND, format!("{e:#}")))?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=31536000"),
        ],
        bytes,
    ))
}

async fn create_post_handler(
    State(node): State<Arc<MoliNode>>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let mut text = String::new();
    let mut image_bytes: Option<Vec<u8>> = None;
    let mut store_in_dht = false;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "text" => {
                text = field
                    .text()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            }
            "store_in_dht" => {
                let val = field
                    .text()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                store_in_dht = val == "true" || val == "1" || val == "on";
            }
            "image" => {
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
                if !bytes.is_empty() {
                    image_bytes = Some(bytes.to_vec());
                }
            }
            _ => {}
        }
    }

    let raw_image = image_bytes
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "image file is required".to_string()))?;

    let post = node
        .publish_post(text, raw_image, store_in_dht)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;

    Ok(Json(post))
}

#[derive(Deserialize)]
struct FetchKeyReq {
    key: String,
}

async fn fetch_post_handler(
    State(node): State<Arc<MoliNode>>,
    Json(req): Json<FetchKeyReq>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let post = node
        .fetch_post_by_key(&req.key)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(post))
}

async fn fetch_timeline_handler(
    State(node): State<Arc<MoliNode>>,
    Json(req): Json<FetchKeyReq>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let posts = node
        .fetch_timeline_by_key(&req.key)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(posts))
}

async fn follow_handler(
    State(node): State<Arc<MoliNode>>,
    Json(req): Json<FetchKeyReq>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = node
        .follow_user(&req.key)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(user))
}

async fn unfollow_handler(
    State(node): State<Arc<MoliNode>>,
    Json(req): Json<FetchKeyReq>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let status = node
        .unfollow_user(&req.key)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(status))
}

async fn refresh_home_handler(
    State(node): State<Arc<MoliNode>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let posts = node
        .refresh_home_timeline()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(Json(posts))
}

#[derive(Deserialize)]
struct ReactReq {
    manifest_key: String,
    kind: String,
    text: Option<String>,
}

async fn react_handler(
    State(node): State<Arc<MoliNode>>,
    Json(req): Json<ReactReq>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let kind = match req.kind.as_str() {
        "like" => ReactionKind::ToggleLike,
        "comment" => ReactionKind::Comment {
            text: req.text.unwrap_or_default(),
        },
        _ => return Err((StatusCode::BAD_REQUEST, "unknown reaction kind".to_string())),
    };
    let reactions = node
        .send_reaction(&req.manifest_key, kind)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(reactions))
}

async fn refresh_reactions_handler(
    State(node): State<Arc<MoliNode>>,
    Json(req): Json<FetchKeyReq>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let reactions = node
        .refresh_post_reactions(&req.key)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(reactions))
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(node): State<Arc<MoliNode>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, node))
}

async fn handle_socket(mut socket: WebSocket, node: Arc<MoliNode>) {
    let mut rx = node.subscribe();
    while let Ok(ev) = rx.recv().await {
        if let Ok(json) = serde_json::to_string(&ev)
            && socket.send(Message::Text(json.into())).await.is_err()
        {
            break;
        }
    }
}
