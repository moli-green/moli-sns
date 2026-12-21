use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use js_sys::Function;
use moli_core::jxl::{ProgressiveJxlDecoder, build_encoded_image, decode_jxl_to_png};
use moli_core::protocol::{
    AppCallRequest, AppCallResponse, CommentEntry, ImageMeta, ImageMode, ImageProfile, LikeEntry,
    PostManifest, PostReactions, ReactionKind, UserTimeline,
};
use moli_core::state::{
    AccountState, BlockedUser, FollowedUser, MAX_FAVORITES, MAX_TIMELINE_POSTS, NodeEvent,
    NodeStatus, OwnedReactionRecord, REHYDRATE_FAVORITE_LIMIT, REHYDRATE_OWNED_LIMIT, UiPost,
    export_account_backup, import_account_backup, normalize_record_key, resolve_reposted_by,
};
use uuid::Uuid;
use veilid_core::{
    CRYPTO_KIND_VLD0, DHTSchema, KeyPair, RecordKey, RouteId, RoutingContext, Target, VeilidAPI,
    VeilidConfig, VeilidUpdate, api_startup,
};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;

const STORAGE_KEY: &str = "moli_sns_account_v1";

struct WasmNode {
    api: VeilidAPI,
    rc: RoutingContext,
    account: AccountState,
    attachment_state: String,
    public_internet_ready: bool,
    route_id: Option<RouteId>,
    route_blob_b64: Option<String>,
    chunk_store: HashMap<String, Vec<Vec<u8>>>,
    posts: Vec<UiPost>,
    event_cb: Function,
}

thread_local! {
    static NODE: RefCell<Option<Rc<RefCell<WasmNode>>>> = const { RefCell::new(None) };
}

#[wasm_bindgen(start)]
pub fn init_panic_hook() {
    console_error_panic_hook::set_once();
}

fn load_account_from_storage(default_name: &str) -> AccountState {
    if let Some(win) = web_sys::window()
        && let Ok(Some(storage)) = win.local_storage()
        && let Ok(Some(raw)) = storage.get_item(STORAGE_KEY)
        && let Ok(mut st) = serde_json::from_str::<AccountState>(&raw)
    {
        st.ensure_user_id(default_name);
        return st;
    }
    let mut st = AccountState::default();
    st.ensure_user_id(default_name);
    st
}

fn save_account_to_storage(account: &AccountState) {
    // Strip heavy cached_posts so localStorage stays small
    let mut compact = account.clone();
    compact.cached_posts.clear();
    compact.favorites.iter_mut().for_each(|f| {
        f.thumb_png_b64.clear();
        f.main_png_b64 = None;
    });
    if let Some(win) = web_sys::window()
        && let Ok(Some(storage)) = win.local_storage()
        && let Ok(json) = serde_json::to_string(&compact)
    {
        let _ = storage.set_item(STORAGE_KEY, &json);
    }
}

fn decode_avatar_jxl_b64(b64: Option<&str>) -> Option<String> {
    let raw = b64?;
    let jxl = BASE64.decode(raw).ok()?;
    let png = decode_jxl_to_png(&jxl).ok()?;
    Some(BASE64.encode(png))
}

fn emit_event(cb: &Function, event: &NodeEvent) {
    if let Ok(json) = serde_json::to_string(event) {
        let _ = cb.call1(&JsValue::NULL, &JsValue::from_str(&json));
    }
}

fn build_status(n: &WasmNode) -> NodeStatus {
    NodeStatus {
        author_name: n.account.author_name.clone(),
        bio: n.account.bio.clone(),
        avatar_png_b64: decode_avatar_jxl_b64(n.account.avatar_jxl_b64.as_deref()),
        attachment_state: n.attachment_state.clone(),
        public_internet_ready: n.public_internet_ready,
        route_ready: n.route_blob_b64.is_some(),
        timeline_key: n.account.timeline_key.clone(),
        node_id: Some(n.account.user_id.clone()),
        following: n.account.following.clone(),
        blocked_users: n.account.blocked_users.clone(),
        hidden_posts: n.account.hidden_posts.clone(),
        my_timeline_posts: n.account.timeline_posts.clone(),
    }
}

fn get_node() -> Result<Rc<RefCell<WasmNode>>, JsValue> {
    NODE.with(|cell| cell.borrow().clone())
        .ok_or_else(|| JsValue::from_str("Veilid node is not started"))
}

fn js_err(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&format!("{e:#}"))
}

#[wasm_bindgen]
pub async fn start_sns(default_name: String, on_event: Function) -> Result<String, JsValue> {
    if let Some(existing) = NODE.with(|cell| cell.borrow().clone()) {
        let st = build_status(&existing.borrow());
        return serde_json::to_string(&st).map_err(js_err);
    }

    let account = load_account_from_storage(&default_name);
    save_account_to_storage(&account);

    let mut config = VeilidConfig::new("moli-sns-wasm", "moli", "wasm", None, None);
    config.protected_store.always_use_insecure_storage = true;
    config.protected_store.allow_insecure_fallback = true;
    // Force WSS + WebTransport only (same as HTTPS pages; zero plain ws://)
    config.network.protocol.ws.connect = false;

    let (tx, mut rx) = tokio_mpsc_lite();
    let update_callback = Arc::new(move |update: VeilidUpdate| {
        tx(update);
    });

    let api = api_startup(update_callback, config)
        .await
        .map_err(js_err)?;
    api.attach().await.map_err(js_err)?;
    let rc = api.routing_context().map_err(js_err)?;

    let favs = account.favorites.clone();
    let node = Rc::new(RefCell::new(WasmNode {
        api,
        rc,
        account,
        attachment_state: "Detached".to_string(),
        public_internet_ready: false,
        route_id: None,
        route_blob_b64: None,
        chunk_store: HashMap::new(),
        posts: Vec::new(),
        event_cb: on_event.clone(),
    }));

    NODE.with(|cell| {
        *cell.borrow_mut() = Some(node.clone());
    });

    // Pump VeilidUpdate events on the Wasm single-threaded executor
    let node_clone = node.clone();
    spawn_local(async move {
        while let Some(update) = rx.next().await {
            handle_update(node_clone.clone(), update).await;
        }
    });

    if !favs.is_empty() {
        emit_event(&on_event, &NodeEvent::FavoritesUpdated { favorites: favs });
    }

    let st = build_status(&node.borrow());
    serde_json::to_string(&st).map_err(js_err)
}

async fn handle_update(node: Rc<RefCell<WasmNode>>, update: VeilidUpdate) {
    match update {
        VeilidUpdate::Attachment(att) => {
            let state_str = format!("{:?}", att.state);
            let ready = att.public_internet_ready;
            let (status, api_dbg) = {
                let mut n = node.borrow_mut();
                n.attachment_state = state_str.clone();
                n.public_internet_ready = ready;
                (build_status(&n), n.api.clone())
            };
            let cb = node.borrow().event_cb.clone();
            emit_event(&cb, &NodeEvent::StatusChanged(status));

            if !ready {
                spawn_local(async move {
                    if let Ok(ni) = api_dbg.debug("nodeinfo".to_string()).await {
                        let summary: String = ni
                            .lines()
                            .filter(|l| {
                                l.contains("PUB:")
                                    || l.contains("Ready:")
                                    || l.contains("Inbound")
                                    || l.contains("Outbound")
                                    || l.contains("Relay")
                                    || l.contains("Needs")
                                    || l.contains("WSS:")
                            })
                            .collect::<Vec<_>>()
                            .join(" | ");
                        web_sys::console::error_1(&JsValue::from_str(&format!(
                            "[Wasm Attachment {state_str} ready={ready}] {summary}"
                        )));
                    }
                });
            }

            if att.public_internet_ready {
                let n2 = node.clone();
                spawn_local(async move {
                    let _ = ensure_private_route(n2.clone()).await;
                    let _ = sync_timeline_dht(n2.clone()).await;
                    rehydrate_active_records(n2).await;
                });
            }
        }
        VeilidUpdate::RouteChange(rc_ev) => {
            let dead = {
                let n = node.borrow();
                n.route_id
                    .as_ref()
                    .is_some_and(|rid| rc_ev.dead_routes.contains(rid))
            };
            if dead {
                {
                    let mut n = node.borrow_mut();
                    n.route_id = None;
                    n.route_blob_b64 = None;
                }
                let n2 = node.clone();
                spawn_local(async move {
                    if ensure_private_route(n2.clone()).await.is_ok() {
                        let _ = sync_timeline_dht(n2).await;
                    }
                });
            }
        }
        VeilidUpdate::AppCall(call) => {
            let n2 = node.clone();
            spawn_local(async move {
                handle_app_call(n2, *call).await;
            });
        }
        _ => {}
    }
}

async fn ensure_private_route(node: Rc<RefCell<WasmNode>>) -> Result<()> {
    let (already, api) = {
        let n = node.borrow();
        (n.route_blob_b64.is_some(), n.api.clone())
    };
    if already {
        return Ok(());
    }
    let route_blob = api.new_private_route().await?;
    let blob_b64 = BASE64.encode(&route_blob.blob);
    let (status, cb) = {
        let mut n = node.borrow_mut();
        n.route_id = Some(route_blob.route_id);
        n.route_blob_b64 = Some(blob_b64);
        (build_status(&n), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::StatusChanged(status));
    Ok(())
}

async fn handle_app_call(node: Rc<RefCell<WasmNode>>, call: veilid_core::VeilidAppCall) {
    let req: AppCallRequest = match serde_json::from_slice(call.message()) {
        Ok(r) => r,
        Err(_) => return,
    };

    let api = node.borrow().api.clone();
    let resp = match req {
        AppCallRequest::GetImageChunk {
            image_id,
            chunk_index,
        } => {
            let n = node.borrow();
            if let Some(chunks) = n.chunk_store.get(&image_id)
                && let Some(data) = chunks.get(chunk_index)
            {
                AppCallResponse::ImageChunk {
                    image_id,
                    chunk_index,
                    data: data.clone(),
                }
            } else {
                AppCallResponse::NotFound {
                    image_id,
                    chunk_index,
                }
            }
        }
        AppCallRequest::SendReaction {
            manifest_key,
            sender_id,
            sender_name,
            sender_timeline_key,
            kind,
        } => {
            match apply_reaction_to_owned_post(
                node,
                &manifest_key,
                sender_id,
                sender_name,
                sender_timeline_key,
                kind,
            )
            .await
            {
                Ok(reactions) => AppCallResponse::ReactionAck { reactions },
                Err(e) => AppCallResponse::ReactionRejected {
                    reason: format!("{e:#}"),
                },
            }
        }
    };

    if let Ok(bytes) = serde_json::to_vec(&resp) {
        let _ = api.app_call_reply(call.id(), bytes).await;
    }
}

async fn apply_reaction_to_owned_post(
    node: Rc<RefCell<WasmNode>>,
    manifest_key: &str,
    sender_id: String,
    sender_name: String,
    sender_timeline_key: Option<String>,
    kind: ReactionKind,
) -> Result<PostReactions> {
    let (rc, owned) = {
        let n = node.borrow();
        let owned = n
            .account
            .owned_reactions
            .get(manifest_key)
            .cloned()
            .ok_or_else(|| anyhow!("post is not owned by this node"))?;
        (n.rc.clone(), owned)
    };

    let rkey = RecordKey::from_str(&owned.reactions_key)?;
    let owner_kp = KeyPair::from_str(&owned.reactions_owner)?;
    let _ = rc.open_dht_record(rkey.clone(), Some(owner_kp), None).await?;

    let mut reactions = match rc.get_dht_value(rkey.clone(), 0, true).await? {
        Some(val) if !val.data().is_empty() => {
            serde_json::from_slice::<PostReactions>(val.data()).unwrap_or_default()
        }
        _ => PostReactions::default(),
    };

    match kind {
        ReactionKind::ToggleLike => {
            if let Some(pos) = reactions.likes.iter().position(|l| l.sender_id == sender_id) {
                reactions.likes.remove(pos);
            } else {
                reactions.likes.push(LikeEntry {
                    sender_id,
                    sender_name,
                    created_at: Utc::now().timestamp(),
                });
            }
        }
        ReactionKind::Comment { text } => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                bail!("comment text is empty");
            }
            let clipped: String = trimmed.chars().take(500).collect();
            reactions.comments.push(CommentEntry {
                id: Uuid::new_v4().to_string(),
                sender_id,
                sender_name,
                sender_timeline_key,
                text: clipped,
                created_at: Utc::now().timestamp(),
            });
        }
    }

    let bytes = serde_json::to_vec(&reactions)?;
    rc.set_dht_value(rkey, 0, bytes, None).await?;

    let cb = {
        let mut n = node.borrow_mut();
        if let Some(p) = n.posts.iter_mut().find(|p| p.manifest_key == manifest_key) {
            p.reactions = reactions.clone();
        }
        if let Some(p) = n
            .account
            .favorites
            .iter_mut()
            .find(|p| p.manifest_key == manifest_key)
        {
            p.reactions = reactions.clone();
        }
        save_account_to_storage(&n.account);
        n.event_cb.clone()
    };

    emit_event(
        &cb,
        &NodeEvent::ReactionsUpdated {
            manifest_key: manifest_key.to_string(),
            reactions: reactions.clone(),
        },
    );
    Ok(reactions)
}

async fn ensure_timeline_record(node: Rc<RefCell<WasmNode>>) -> Result<RecordKey> {
    let (existing, rc) = {
        let n = node.borrow();
        (n.account.timeline_key.clone(), n.rc.clone())
    };
    if let Some(k) = existing {
        return RecordKey::from_str(&k).map_err(|e| anyhow!("{e}"));
    }

    let rec = rc
        .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(1)?, None)
        .await?;
    let k = rec.key();
    let owner = rec.owner_keypair();
    let (status, cb) = {
        let mut n = node.borrow_mut();
        n.account.timeline_key = Some(k.to_string());
        n.account.timeline_owner = owner.map(|kp| kp.to_string());
        save_account_to_storage(&n.account);
        (build_status(&n), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::StatusChanged(status));
    Ok(k)
}

async fn sync_timeline_dht(node: Rc<RefCell<WasmNode>>) -> Result<()> {
    let (rc, tl_key_str, tl_owner_str, timeline) = {
        let n = node.borrow();
        let Some(k) = n.account.timeline_key.clone() else {
            return Ok(());
        };
        let tl = UserTimeline {
            author_name: n.account.author_name.clone(),
            bio: n.account.bio.clone(),
            avatar_jxl_b64: n.account.avatar_jxl_b64.clone(),
            route_blob: n.route_blob_b64.clone(),
            post_keys: n.account.timeline_posts.clone(),
        };
        (n.rc.clone(), k, n.account.timeline_owner.clone(), tl)
    };
    let rk = RecordKey::from_str(&tl_key_str)?;
    let owner = tl_owner_str.as_deref().and_then(|s| KeyPair::from_str(s).ok());
    let _ = rc.open_dht_record(rk.clone(), owner, None).await?;
    rc.set_dht_value(rk, 0, serde_json::to_vec(&timeline)?, None)
        .await?;
    Ok(())
}

#[wasm_bindgen]
pub async fn update_profile(
    author_name: String,
    bio: String,
    avatar_jxl: Option<Vec<u8>>,
    clear_avatar: bool,
) -> Result<String, JsValue> {
    let node = get_node()?;
    let name = author_name.trim().to_string();
    if name.is_empty() {
        return Err(JsValue::from_str("author_name cannot be empty"));
    }

    let (ready, status, cb) = {
        let mut n = node.borrow_mut();
        n.account.author_name = name.clone();
        n.account.bio = bio.trim().to_string();
        if clear_avatar {
            n.account.avatar_jxl_b64 = None;
        } else if let Some(bytes) = avatar_jxl
            && !bytes.is_empty()
        {
            n.account.avatar_jxl_b64 = Some(BASE64.encode(bytes));
        }
        save_account_to_storage(&n.account);
        (n.public_internet_ready, build_status(&n), n.event_cb.clone())
    };
    if ready {
        let _ = sync_timeline_dht(node).await;
    }
    emit_event(&cb, &NodeEvent::StatusChanged(status.clone()));
    serde_json::to_string(&status).map_err(js_err)
}

#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub async fn publish_post(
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
) -> Result<String, JsValue> {
    let node = get_node()?;
    if !node.borrow().public_internet_ready {
        return Err(JsValue::from_str("Veilid is not attached to public internet yet"));
    }

    let _ = ensure_private_route(node.clone()).await;
    let _ = ensure_timeline_record(node.clone()).await.map_err(js_err)?;

    let t_mode = parse_mode(&thumb_mode);
    let m_mode = parse_mode(&main_mode);
    let thumb = build_encoded_image(ImageProfile::Thumb, thumb_w, thumb_h, t_mode, thumb_jxl);
    let main = build_encoded_image(ImageProfile::Main, main_w, main_h, m_mode, main_jxl);

    let thumb_png = decode_jxl_to_png(&thumb.jxl_bytes).map_err(js_err)?;
    let main_png = decode_jxl_to_png(&main.jxl_bytes).map_err(js_err)?;

    let rc = {
        let mut n = node.borrow_mut();
        n.chunk_store
            .insert(main.meta.image_id.clone(), main.chunks.clone());
        n.rc.clone()
    };

    let mut main_meta = main.meta.clone();
    if main_meta.chunk_count >= 8 || store_in_dht {
        let subkey_cnt = u16::try_from(main_meta.chunk_count).map_err(js_err)?;
        let img_rec = rc
            .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(subkey_cnt).map_err(js_err)?, None)
            .await
            .map_err(js_err)?;
        let img_key = img_rec.key();
        for (idx, chunk) in main.chunks.iter().enumerate() {
            rc.set_dht_value(img_key.clone(), idx as u32, chunk.clone(), None)
                .await
                .map_err(js_err)?;
        }
        main_meta.dht_key = Some(img_key.to_string());
    }

    let reactions_rec = rc
        .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(1).map_err(js_err)?, None)
        .await
        .map_err(js_err)?;
    let reactions_key = reactions_rec.key();
    let reactions_owner = reactions_rec
        .owner_keypair()
        .ok_or_else(|| JsValue::from_str("missing reactions owner keypair"))?;
    let init_reactions = PostReactions::default();
    rc.set_dht_value(
        reactions_key.clone(),
        0,
        serde_json::to_vec(&init_reactions).map_err(js_err)?,
        None,
    )
    .await
    .map_err(js_err)?;

    let (author_name, author_bio, author_avatar_jxl_b64, author_avatar_png_b64, author_tl_key, route_blob_b64) = {
        let n = node.borrow();
        (
            n.account.author_name.clone(),
            n.account.bio.clone(),
            n.account.avatar_jxl_b64.clone(),
            decode_avatar_jxl_b64(n.account.avatar_jxl_b64.as_deref()),
            n.account.timeline_key.clone(),
            n.route_blob_b64.clone(),
        )
    };

    let post_id = Uuid::new_v4().to_string();
    let mut manifest = PostManifest {
        post_id: post_id.clone(),
        author_name: author_name.clone(),
        author_bio: author_bio.clone(),
        author_avatar_jxl_b64,
        author_timeline_key: author_tl_key.clone(),
        text: text.clone(),
        created_at: Utc::now().timestamp(),
        thumb: thumb.meta.clone(),
        main: Some(main_meta.clone()),
        author_route_blob: route_blob_b64.clone(),
        reactions_dht_key: Some(reactions_key.to_string()),
        manifest_key: None,
    };

    let post_rec = rc
        .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(2).map_err(js_err)?, None)
        .await
        .map_err(js_err)?;
    let post_key = post_rec.key();
    let post_key_str = post_key.to_string();
    manifest.manifest_key = Some(post_key_str.clone());

    rc.set_dht_value(
        post_key.clone(),
        0,
        serde_json::to_vec(&manifest).map_err(js_err)?,
        None,
    )
    .await
    .map_err(js_err)?;
    rc.set_dht_value(post_key, 1, thumb.jxl_bytes.clone(), None)
        .await
        .map_err(js_err)?;

    {
        let mut n = node.borrow_mut();
        n.account.owned_reactions.insert(
            post_key_str.clone(),
            OwnedReactionRecord {
                reactions_key: reactions_key.to_string(),
                reactions_owner: reactions_owner.to_string(),
                main_dht_key: main_meta.dht_key.clone(),
            },
        );
        n.account.timeline_posts.insert(0, post_key_str.clone());
        save_account_to_storage(&n.account);
    }
    let _ = sync_timeline_dht(node.clone()).await;

    let transport = if main_meta.dht_key.is_some() {
        "DHT + PrivateRoute".to_string()
    } else {
        "PrivateRoute".to_string()
    };

    let ui_post = UiPost {
        post_id,
        manifest_key: post_key_str,
        author_name,
        reposted_by: None,
        author_bio,
        author_avatar_png_b64,
        author_timeline_key: author_tl_key,
        author_route_blob: route_blob_b64,
        reactions_dht_key: Some(reactions_key.to_string()),
        main_dht_key: main_meta.dht_key.clone(),
        text,
        created_at: manifest.created_at,
        thumb_url: String::new(),
        main_url: None,
        thumb_png_b64: BASE64.encode(&thumb_png),
        main_png_b64: Some(BASE64.encode(&main_png)),
        thumb_bytes: thumb.meta.total_bytes,
        main_bytes: Some(main_meta.total_bytes),
        main_chunk_count: main_meta.chunk_count,
        main_received_chunks: main_meta.chunk_count,
        main_mode: Some(format!("{:?}", main_meta.mode)),
        transport,
        is_complete: true,
        reactions: init_reactions,
    };

    let cb = {
        let mut n = node.borrow_mut();
        push_timeline_post(&mut n.posts, ui_post.clone());
        n.event_cb.clone()
    };
    emit_event(&cb, &NodeEvent::PostAdded { post: ui_post.clone() });

    serde_json::to_string(&ui_post).map_err(js_err)
}

#[wasm_bindgen]
pub async fn fetch_post_by_key(key_str: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let post = fetch_post_inner(node, &key_str, None)
        .await
        .map_err(js_err)?;
    serde_json::to_string(&post).map_err(js_err)
}

async fn fetch_post_inner(
    node: Rc<RefCell<WasmNode>>,
    key_str: &str,
    reposter: Option<(&str, &str)>,
) -> Result<UiPost> {
    let key_trimmed = normalize_record_key(key_str);
    let rk = RecordKey::from_str(&key_trimmed).map_err(|e| anyhow!("{e}"))?;
    let rc = node.borrow().rc.clone();

    let _ = rc.open_dht_record(rk.clone(), None, None).await?;
    let manifest_val = rc
        .get_dht_value(rk.clone(), 0, true)
        .await?
        .ok_or_else(|| anyhow!("post manifest is empty"))?;
    let manifest: PostManifest = serde_json::from_slice(manifest_val.data())?;

    if node
        .borrow()
        .account
        .is_author_blocked(manifest.author_timeline_key.as_deref())
    {
        bail!("post author is blocked");
    }

    let reposted_by =
        resolve_reposted_by(manifest.author_timeline_key.as_deref(), reposter);

    let thumb_val = rc
        .get_dht_value(rk, 1, true)
        .await?
        .ok_or_else(|| anyhow!("post thumb is empty"))?;
    let thumb_png = decode_jxl_to_png(thumb_val.data())?;

    let mut reactions = PostReactions::default();
    if let Some(ref rkey_str) = manifest.reactions_dht_key
        && let Ok(rkey) = RecordKey::from_str(rkey_str)
        && rc.open_dht_record(rkey.clone(), None, None).await.is_ok()
        && let Ok(Some(val)) = rc.get_dht_value(rkey, 0, true).await
        && let Ok(r) = serde_json::from_slice::<PostReactions>(val.data())
    {
        reactions = r;
    }

    let main_meta = manifest.main.clone();
    let existing_main = {
        let n = node.borrow();
        n.posts
            .iter()
            .find(|p| p.manifest_key == key_trimmed && p.is_complete)
            .and_then(|p| p.main_png_b64.clone())
    };

    let ui_post = UiPost {
        post_id: manifest.post_id.clone(),
        manifest_key: key_trimmed,
        author_name: manifest.author_name.clone(),
        reposted_by,
        author_bio: manifest.author_bio.clone(),
        author_avatar_png_b64: decode_avatar_jxl_b64(manifest.author_avatar_jxl_b64.as_deref()),
        author_timeline_key: manifest.author_timeline_key.clone(),
        author_route_blob: manifest.author_route_blob.clone(),
        reactions_dht_key: manifest.reactions_dht_key.clone(),
        main_dht_key: main_meta.as_ref().and_then(|m| m.dht_key.clone()),
        text: manifest.text.clone(),
        created_at: manifest.created_at,
        thumb_url: String::new(),
        main_url: None,
        thumb_png_b64: BASE64.encode(&thumb_png),
        main_png_b64: existing_main.clone(),
        thumb_bytes: manifest.thumb.total_bytes,
        main_bytes: main_meta.as_ref().map(|m| m.total_bytes),
        main_chunk_count: main_meta.as_ref().map(|m| m.chunk_count).unwrap_or(0),
        main_received_chunks: if existing_main.is_some() {
            main_meta.as_ref().map(|m| m.chunk_count).unwrap_or(0)
        } else {
            0
        },
        main_mode: main_meta.as_ref().map(|m| format!("{:?}", m.mode)),
        transport: if main_meta.as_ref().and_then(|m| m.dht_key.as_ref()).is_some() {
            "DHT".to_string()
        } else {
            "PrivateRoute".to_string()
        },
        is_complete: main_meta.is_none() || existing_main.is_some(),
        reactions,
    };

    let cb = {
        let mut n = node.borrow_mut();
        push_timeline_post(&mut n.posts, ui_post.clone());
        n.event_cb.clone()
    };
    emit_event(&cb, &NodeEvent::PostAdded { post: ui_post.clone() });

    if existing_main.is_none()
        && let Some(meta) = main_meta
    {
        let n2 = node.clone();
        let pid = manifest.post_id.clone();
        let rblob = manifest.author_route_blob.clone();
        spawn_local(async move {
            let _ = fetch_main_progressive(n2, pid, meta, rblob).await;
        });
    }

    Ok(ui_post)
}

async fn fetch_main_progressive(
    node: Rc<RefCell<WasmNode>>,
    post_id: String,
    meta: ImageMeta,
    route_blob_b64: Option<String>,
) -> Result<()> {
    let mut decoder = ProgressiveJxlDecoder::new(&meta);
    let (rc, api) = {
        let n = node.borrow();
        (n.rc.clone(), n.api.clone())
    };

    if let Some(dht_key_str) = &meta.dht_key {
        let img_key = RecordKey::from_str(dht_key_str)?;
        let _ = rc.open_dht_record(img_key.clone(), None, None).await?;
        for idx in 0..meta.chunk_count {
            let val = rc
                .get_dht_value(img_key.clone(), idx as u32, true)
                .await?
                .ok_or_else(|| anyhow!("missing DHT chunk {idx}"))?;
            emit_progressive(&node, &post_id, &mut decoder, idx, val.data().to_vec(), "DHT")?;
        }
        return Ok(());
    }

    let blob_b64 = route_blob_b64.ok_or_else(|| anyhow!("no route_blob"))?;
    let blob = BASE64.decode(blob_b64)?;
    let route_id = api.import_remote_private_route(blob)?;

    for idx in 0..meta.chunk_count {
        let req = AppCallRequest::GetImageChunk {
            image_id: meta.image_id.clone(),
            chunk_index: idx,
        };
        let resp_bytes = rc
            .app_call(Target::RouteId(route_id.clone()), serde_json::to_vec(&req)?)
            .await?;
        let resp: AppCallResponse = serde_json::from_slice(&resp_bytes)?;
        match resp {
            AppCallResponse::ImageChunk { data, .. } => {
                emit_progressive(&node, &post_id, &mut decoder, idx, data, "PrivateRoute")?;
            }
            _ => bail!("chunk {idx} not found"),
        }
    }
    Ok(())
}

fn emit_progressive(
    node: &Rc<RefCell<WasmNode>>,
    post_id: &str,
    decoder: &mut ProgressiveJxlDecoder,
    chunk_index: usize,
    data: Vec<u8>,
    transport: &str,
) -> Result<()> {
    let step = decoder.push_chunk(chunk_index, data)?;
    let png_b64 = step.png_bytes.map(|b| BASE64.encode(b));
    let cb = {
        let mut n = node.borrow_mut();
        if let Some(p) = n.posts.iter_mut().find(|p| p.post_id == post_id) {
            p.main_received_chunks = step.received_count;
            if let Some(ref b64) = png_b64 {
                p.main_png_b64 = Some(b64.clone());
            }
            p.is_complete = step.is_complete;
        }
        if let Some(p) = n.account.favorites.iter_mut().find(|p| p.post_id == post_id) {
            p.main_received_chunks = step.received_count;
            if let Some(ref b64) = png_b64 {
                p.main_png_b64 = Some(b64.clone());
            }
            p.is_complete = step.is_complete;
        }
        n.event_cb.clone()
    };

    emit_event(
        &cb,
        &NodeEvent::ImageProgress {
            post_id: post_id.to_string(),
            received_chunks: step.received_count,
            chunk_count: step.chunk_count,
            png_b64,
            main_url: None,
            is_complete: step.is_complete,
            transport: transport.to_string(),
        },
    );
    Ok(())
}

#[wasm_bindgen]
pub async fn follow_user(timeline_key_str: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let key_trimmed = normalize_record_key(&timeline_key_str);
    let rk = RecordKey::from_str(&key_trimmed).map_err(js_err)?;
    let rc = node.borrow().rc.clone();

    let _ = rc.open_dht_record(rk.clone(), None, None).await.map_err(js_err)?;
    let val = rc
        .get_dht_value(rk, 0, true)
        .await
        .map_err(js_err)?
        .ok_or_else(|| JsValue::from_str("timeline record is empty"))?;
    let tl: UserTimeline = serde_json::from_slice(val.data()).map_err(js_err)?;

    let user = FollowedUser {
        timeline_key: key_trimmed.clone(),
        author_name: tl.author_name.clone(),
        bio: tl.bio.clone(),
        avatar_png_b64: decode_avatar_jxl_b64(tl.avatar_jxl_b64.as_deref()),
        route_blob: tl.route_blob.clone(),
    };

    let (status, cb) = {
        let mut n = node.borrow_mut();
        n.account.following.retain(|u| u.timeline_key != key_trimmed);
        n.account.following.push(user.clone());
        save_account_to_storage(&n.account);
        (build_status(&n), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::StatusChanged(status));

    for pk in tl.post_keys.into_iter().take(10) {
        let _ = fetch_post_inner(node.clone(), &pk, Some((&key_trimmed, &tl.author_name))).await;
    }

    serde_json::to_string(&user).map_err(js_err)
}

#[wasm_bindgen]
pub fn unfollow_user(timeline_key_str: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let key_trimmed = timeline_key_str.trim().to_string();
    let (status, cb) = {
        let mut n = node.borrow_mut();
        n.account.following.retain(|u| u.timeline_key != key_trimmed);
        save_account_to_storage(&n.account);
        (build_status(&n), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::StatusChanged(status.clone()));
    serde_json::to_string(&status).map_err(js_err)
}

#[wasm_bindgen]
pub async fn refresh_home() -> Result<(), JsValue> {
    let node = get_node()?;
    let (following, own_keys) = {
        let n = node.borrow();
        (n.account.following.clone(), n.account.timeline_posts.clone())
    };
    for pk in own_keys.into_iter().take(10) {
        let already = node.borrow().posts.iter().any(|p| p.manifest_key == pk);
        if !already {
            let _ = fetch_post_inner(node.clone(), &pk, None).await;
        }
    }
    for u in following {
        let rc = node.borrow().rc.clone();
        if let Ok(rk) = RecordKey::from_str(&u.timeline_key)
            && rc.open_dht_record(rk.clone(), None, None).await.is_ok()
            && let Ok(Some(val)) = rc.get_dht_value(rk, 0, true).await
            && let Ok(tl) = serde_json::from_slice::<UserTimeline>(val.data())
        {
            for pk in tl.post_keys.into_iter().take(10) {
                let _ = fetch_post_inner(node.clone(), &pk, Some((&u.timeline_key, &tl.author_name)))
                    .await;
            }
        }
    }
    Ok(())
}

#[wasm_bindgen]
pub async fn send_reaction(
    manifest_key: String,
    kind_str: String,
    comment_text: Option<String>,
) -> Result<String, JsValue> {
    let node = get_node()?;
    let kind = match kind_str.as_str() {
        "like" => ReactionKind::ToggleLike,
        "comment" => ReactionKind::Comment {
            text: comment_text.unwrap_or_default(),
        },
        _ => return Err(JsValue::from_str("unknown reaction kind")),
    };

    let (is_owned, sender_id, sender_name, sender_timeline_key, rc, api, route_blob_b64, author_tl_key) = {
        let n = node.borrow();
        let is_owned = n.account.owned_reactions.contains_key(&manifest_key);
        let p = n.posts.iter().find(|p| p.manifest_key == manifest_key);
        (
            is_owned,
            n.account.user_id.clone(),
            n.account.author_name.clone(),
            n.account.timeline_key.clone(),
            n.rc.clone(),
            n.api.clone(),
            p.and_then(|x| x.author_route_blob.clone()),
            p.and_then(|x| x.author_timeline_key.clone()),
        )
    };

    if is_owned {
        let reactions = apply_reaction_to_owned_post(
            node,
            &manifest_key,
            sender_id,
            sender_name,
            sender_timeline_key,
            kind,
        )
        .await
        .map_err(js_err)?;
        return serde_json::to_string(&reactions).map_err(js_err);
    }

    let mut candidate_blob = route_blob_b64;
    if let Some(tl_key) = &author_tl_key
        && let Ok(rk) = RecordKey::from_str(tl_key)
        && rc.open_dht_record(rk.clone(), None, None).await.is_ok()
        && let Ok(Some(val)) = rc.get_dht_value(rk, 0, true).await
        && let Ok(tl) = serde_json::from_slice::<UserTimeline>(val.data())
        && tl.route_blob.is_some()
    {
        candidate_blob = tl.route_blob;
    }

    let blob_b64 = candidate_blob
        .ok_or_else(|| JsValue::from_str("author private route is not available"))?;
    let blob = BASE64.decode(blob_b64).map_err(js_err)?;
    let route_id = api.import_remote_private_route(blob).map_err(js_err)?;

    let req = AppCallRequest::SendReaction {
        manifest_key: manifest_key.clone(),
        sender_id,
        sender_name,
        sender_timeline_key,
        kind,
    };
    let resp_bytes = rc
        .app_call(Target::RouteId(route_id), serde_json::to_vec(&req).map_err(js_err)?)
        .await
        .map_err(js_err)?;
    let resp: AppCallResponse = serde_json::from_slice(&resp_bytes).map_err(js_err)?;
    match resp {
        AppCallResponse::ReactionAck { reactions } => {
            let cb = {
                let mut n = node.borrow_mut();
                if let Some(p) = n.posts.iter_mut().find(|p| p.manifest_key == manifest_key) {
                    p.reactions = reactions.clone();
                }
                n.event_cb.clone()
            };
            emit_event(
                &cb,
                &NodeEvent::ReactionsUpdated {
                    manifest_key,
                    reactions: reactions.clone(),
                },
            );
            serde_json::to_string(&reactions).map_err(js_err)
        }
        AppCallResponse::ReactionRejected { reason } => Err(JsValue::from_str(&reason)),
        _ => Err(JsValue::from_str("unexpected AppCallResponse")),
    }
}

#[wasm_bindgen]
pub fn get_status() -> Result<String, JsValue> {
    let node = get_node()?;
    let n = node.borrow();
    serde_json::to_string(&build_status(&n)).map_err(js_err)
}

#[wasm_bindgen]
pub fn list_posts() -> Result<String, JsValue> {
    let node = get_node()?;
    let n = node.borrow();
    serde_json::to_string(&n.posts).map_err(js_err)
}

#[wasm_bindgen]
pub fn list_favorites() -> Result<String, JsValue> {
    let node = get_node()?;
    let n = node.borrow();
    serde_json::to_string(&n.account.favorites).map_err(js_err)
}

#[wasm_bindgen]
pub async fn toggle_repost(manifest_key: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let key_trimmed = manifest_key.trim().to_string();
    if key_trimmed.is_empty() {
        return Err(JsValue::from_str("manifest key is empty"));
    }
    let ready = {
        let mut n = node.borrow_mut();
        n.account.toggle_timeline_post(&key_trimmed);
        save_account_to_storage(&n.account);
        n.public_internet_ready
    };
    if ready {
        let _ = sync_timeline_dht(node.clone()).await;
    }
    let (status, cb) = {
        let n = node.borrow();
        (build_status(&n), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::StatusChanged(status.clone()));
    serde_json::to_string(&status).map_err(js_err)
}

#[wasm_bindgen]
pub fn block_user(timeline_key: String, author_name: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let key_trimmed = timeline_key.trim().to_string();
    if key_trimmed.is_empty() {
        return Err(JsValue::from_str("timeline key is empty"));
    }
    let (status, favs, cb) = {
        let mut n = node.borrow_mut();
        if !n
            .account
            .blocked_users
            .iter()
            .any(|b| b.timeline_key == key_trimmed)
        {
            n.account.blocked_users.push(BlockedUser {
                timeline_key: key_trimmed.clone(),
                author_name,
                blocked_at: Utc::now().timestamp(),
            });
        }
        n.account.following.retain(|u| u.timeline_key != key_trimmed);
        n.posts
            .retain(|p| p.author_timeline_key.as_deref() != Some(key_trimmed.as_str()));
        n.account
            .favorites
            .retain(|p| p.author_timeline_key.as_deref() != Some(key_trimmed.as_str()));
        save_account_to_storage(&n.account);
        (
            build_status(&n),
            n.account.favorites.clone(),
            n.event_cb.clone(),
        )
    };
    emit_event(&cb, &NodeEvent::FavoritesUpdated { favorites: favs });
    emit_event(&cb, &NodeEvent::StatusChanged(status.clone()));
    serde_json::to_string(&status).map_err(js_err)
}

#[wasm_bindgen]
pub fn unblock_user(timeline_key: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let key_trimmed = timeline_key.trim().to_string();
    let (status, cb) = {
        let mut n = node.borrow_mut();
        n.account
            .blocked_users
            .retain(|b| b.timeline_key != key_trimmed);
        save_account_to_storage(&n.account);
        (build_status(&n), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::StatusChanged(status.clone()));
    serde_json::to_string(&status).map_err(js_err)
}

#[wasm_bindgen]
pub fn hide_post(manifest_key: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let key_trimmed = manifest_key.trim().to_string();
    let (status, cb) = {
        let mut n = node.borrow_mut();
        if !key_trimmed.is_empty() && !n.account.hidden_posts.contains(&key_trimmed) {
            n.account.hidden_posts.push(key_trimmed.clone());
        }
        n.posts.retain(|p| p.manifest_key != key_trimmed);
        save_account_to_storage(&n.account);
        (build_status(&n), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::StatusChanged(status.clone()));
    serde_json::to_string(&status).map_err(js_err)
}

#[wasm_bindgen]
pub fn toggle_favorite(manifest_key: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let (favs, cb) = {
        let mut n = node.borrow_mut();
        if let Some(pos) = n
            .account
            .favorites
            .iter()
            .position(|p| p.manifest_key == manifest_key)
        {
            n.account.favorites.remove(pos);
        } else if let Some(post) = n.posts.iter().find(|p| p.manifest_key == manifest_key).cloned() {
            n.account.favorites.insert(0, post);
            if n.account.favorites.len() > MAX_FAVORITES {
                n.account.favorites.truncate(MAX_FAVORITES);
            }
        }
        save_account_to_storage(&n.account);
        (n.account.favorites.clone(), n.event_cb.clone())
    };
    emit_event(&cb, &NodeEvent::FavoritesUpdated { favorites: favs.clone() });
    serde_json::to_string(&favs).map_err(js_err)
}

#[wasm_bindgen]
pub fn export_backup() -> Result<String, JsValue> {
    let node = get_node()?;
    let n = node.borrow();
    export_account_backup(&n.account).map_err(js_err)
}

#[wasm_bindgen]
pub async fn import_backup(json_str: String) -> Result<String, JsValue> {
    let node = get_node()?;
    let imported = import_account_backup(&json_str).map_err(js_err)?;
    let (ready, status, cb) = {
        let mut n = node.borrow_mut();
        n.account = imported;
        save_account_to_storage(&n.account);
        (n.public_internet_ready, build_status(&n), n.event_cb.clone())
    };
    if ready {
        let _ = sync_timeline_dht(node.clone()).await;
        rehydrate_active_records(node).await;
    }
    emit_event(&cb, &NodeEvent::StatusChanged(status.clone()));
    serde_json::to_string(&status).map_err(js_err)
}

async fn rehydrate_active_records(node: Rc<RefCell<WasmNode>>) {
    let (rc, keys) = {
        let n = node.borrow();
        let mut keys: Vec<(String, Option<KeyPair>)> = Vec::new();
        if let Some(ref tl) = n.account.timeline_key {
            let kp = n
                .account
                .timeline_owner
                .as_deref()
                .and_then(|s| KeyPair::from_str(s).ok());
            keys.push((tl.clone(), kp));
        }
        for mk in n.account.timeline_posts.iter().take(REHYDRATE_OWNED_LIMIT) {
            keys.push((mk.clone(), None));
            if let Some(owned) = n.account.owned_reactions.get(mk) {
                let kp = KeyPair::from_str(&owned.reactions_owner).ok();
                keys.push((owned.reactions_key.clone(), kp));
                if let Some(ref img) = owned.main_dht_key {
                    keys.push((img.clone(), None));
                }
            }
        }
        for fav in n.account.favorites.iter().take(REHYDRATE_FAVORITE_LIMIT) {
            keys.push((fav.manifest_key.clone(), None));
            if let Some(ref rk) = fav.reactions_dht_key {
                keys.push((rk.clone(), None));
            }
            if let Some(ref mk) = fav.main_dht_key {
                keys.push((mk.clone(), None));
            }
        }
        (n.rc.clone(), keys)
    };

    for (key_str, owner) in keys {
        if let Ok(rk) = RecordKey::from_str(&key_str) {
            let _ = rc.open_dht_record(rk, owner, None).await;
        }
    }
}

fn push_timeline_post(posts: &mut Vec<UiPost>, post: UiPost) {
    posts.retain(|p| p.manifest_key != post.manifest_key);
    posts.insert(0, post);
    if posts.len() > MAX_TIMELINE_POSTS {
        posts.truncate(MAX_TIMELINE_POSTS);
    }
}

fn parse_mode(s: &str) -> ImageMode {
    if s.eq_ignore_ascii_case("modular") {
        ImageMode::Modular
    } else {
        ImageMode::VarDct
    }
}

// Lightweight Send+Sync async channel for Wasm
fn tokio_mpsc_lite<T: Send + 'static>() -> (impl Fn(T) + Clone + Send + Sync, LocalReceiver<T>) {
    let queue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let waker: Arc<std::sync::Mutex<Option<std::task::Waker>>> =
        Arc::new(std::sync::Mutex::new(None));
    let q_tx = queue.clone();
    let w_tx = waker.clone();
    let tx = move |item: T| {
        if let Ok(mut q) = q_tx.lock() {
            q.push_back(item);
        }
        if let Ok(mut w) = w_tx.lock()
            && let Some(waker) = w.take()
        {
            waker.wake();
        }
    };
    (tx, LocalReceiver { queue, waker })
}

struct LocalReceiver<T> {
    queue: Arc<std::sync::Mutex<std::collections::VecDeque<T>>>,
    waker: Arc<std::sync::Mutex<Option<std::task::Waker>>>,
}

impl<T> LocalReceiver<T> {
    fn next(&mut self) -> impl std::future::Future<Output = Option<T>> + '_ {
        std::future::poll_fn(|cx| {
            if let Ok(mut q) = self.queue.lock()
                && let Some(item) = q.pop_front()
            {
                return std::task::Poll::Ready(Some(item));
            }
            if let Ok(mut w) = self.waker.lock() {
                *w = Some(cx.waker().clone());
            }
            std::task::Poll::Pending
        })
    }
}
