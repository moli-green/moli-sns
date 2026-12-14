use std::sync::Arc;

use moli_core::protocol::{PostReactions, ReactionKind};
use moli_core::state::{FollowedUser, NodeStatus, UiPost};
use tauri::State;

use crate::security::validate_external_url;
use crate::MoliNode;

pub(crate) struct NodeState(pub(crate) Arc<tokio::sync::RwLock<Option<Arc<MoliNode>>>>);

async fn get_node(state: &State<'_, NodeState>) -> Result<Arc<MoliNode>, String> {
    state
        .0
        .read()
        .await
        .clone()
        .ok_or_else(|| "Veilid node is still starting...".to_string())
}

#[tauri::command]
pub(crate) async fn get_status(state: State<'_, NodeState>) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    Ok(node.status().await)
}

#[tauri::command]
pub(crate) async fn list_posts(state: State<'_, NodeState>) -> Result<Vec<UiPost>, String> {
    let node = get_node(&state).await?;
    Ok(node.list_posts().await)
}

#[tauri::command]
pub(crate) async fn list_favorites(state: State<'_, NodeState>) -> Result<Vec<UiPost>, String> {
    let node = get_node(&state).await?;
    Ok(node.list_favorites().await)
}

#[tauri::command]
pub(crate) async fn read_image_b64(state: State<'_, NodeState>, filename: String) -> Result<String, String> {
    let node = get_node(&state).await?;
    node.read_image_b64(&filename)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn update_profile(
    state: State<'_, NodeState>,
    author_name: String,
    bio: String,
    avatar_jxl: Option<Vec<u8>>,
    clear_avatar: bool,
) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.update_profile(author_name, bio, avatar_jxl, clear_avatar)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub(crate) async fn publish_post(
    state: State<'_, NodeState>,
    text: String,
    thumb_jxl: Vec<u8>,
    thumb_w: u32,
    thumb_h: u32,
    thumb_mode: String,
    main_jxl: Vec<u8>,
    main_w: u32,
    main_h: u32,
    main_mode: String,
    store_in_dht: bool,
) -> Result<UiPost, String> {
    let node = get_node(&state).await?;
    node.publish_post(
        text,
        thumb_jxl,
        thumb_w,
        thumb_h,
        thumb_mode,
        main_jxl,
        main_w,
        main_h,
        main_mode,
        store_in_dht,
    )
    .await
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn fetch_post_by_key(state: State<'_, NodeState>, key: String) -> Result<UiPost, String> {
    let node = get_node(&state).await?;
    node.fetch_post_by_key(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn follow_user(state: State<'_, NodeState>, key: String) -> Result<FollowedUser, String> {
    let node = get_node(&state).await?;
    node.follow_user(&key).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn unfollow_user(state: State<'_, NodeState>, key: String) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.unfollow_user(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn block_user(
    state: State<'_, NodeState>,
    timeline_key: String,
    author_name: String,
) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.block_user(&timeline_key, &author_name)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn unblock_user(
    state: State<'_, NodeState>,
    timeline_key: String,
) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.unblock_user(&timeline_key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn hide_post(state: State<'_, NodeState>, manifest_key: String) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.hide_post(&manifest_key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn refresh_home(state: State<'_, NodeState>) -> Result<(), String> {
    let node = get_node(&state).await?;
    node.refresh_home_timeline()
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn send_reaction(
    state: State<'_, NodeState>,
    manifest_key: String,
    kind: String,
    text: Option<String>,
) -> Result<PostReactions, String> {
    let node = get_node(&state).await?;
    let rk = match kind.as_str() {
        "like" => ReactionKind::ToggleLike,
        "comment" => ReactionKind::Comment {
            text: text.unwrap_or_default(),
        },
        _ => return Err("unknown reaction kind".to_string()),
    };
    node.send_reaction(&manifest_key, rk)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn toggle_favorite(state: State<'_, NodeState>, key: String) -> Result<Vec<UiPost>, String> {
    let node = get_node(&state).await?;
    node.toggle_favorite(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn toggle_repost(state: State<'_, NodeState>, key: String) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.toggle_repost(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn on_app_resume(state: State<'_, NodeState>) -> Result<(), String> {
    let node = get_node(&state).await?;
    if node.state.read().await.public_internet_ready {
        let _ = node.ensure_private_route().await;
        node.flush_pending_reactions().await;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    validate_external_url(&url).map_err(|e| format!("{e:#}"))?;
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        std::process::Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("failed to open url: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "ios")]
    {
        app.run_on_main_thread(move || {
            use objc2_foundation::{MainThreadMarker, NSDictionary, NSString, NSURL};
            use objc2_ui_kit::UIApplication;
            if let Some(mtm) = MainThreadMarker::new() {
                let ns_str = NSString::from_str(&url);
                if let Some(ns_url) = NSURL::URLWithString(&ns_str) {
                    let ui_app = UIApplication::sharedApplication(mtm);
                    let opts = NSDictionary::new();
                    unsafe {
                        ui_app.openURL_options_completionHandler(&ns_url, &opts, None);
                    }
                }
            }
        })
        .map_err(|e| format!("failed to dispatch url open: {e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        std::process::Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("failed to open url: {e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        let _ = app;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .spawn()
            .map_err(|e| format!("failed to open url: {e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "android")]
    {
        let _ = app;
        let (vm, main_cls) = crate::ANDROID_MAIN_ACTIVITY
            .get()
            .ok_or_else(|| "Android activity not initialized".to_string())?;
        let opened = vm
            .attach_current_thread(|env| -> jni::errors::Result<bool> {
                let jurl = env.new_string(&url)?;
                let res = env.call_static_method(
                    main_cls,
                    jni::jni_str!("openExternalUrl"),
                    jni::jni_sig!("(Ljava/lang/String;)Z"),
                    &[jni::objects::JValue::Object(&jurl)],
                )?;
                res.z()
            })
            .map_err(|e| format!("failed to open external url on Android: {e}"))?;
        if !opened {
            return Err("No app available to open this link".to_string());
        }
        return Ok(());
    }
}

