use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use moli_core::jxl::{ProgressiveJxlDecoder, build_encoded_image, decode_jxl_to_png};
use moli_core::protocol::{
    AppCallRequest, AppCallResponse, CommentEntry, ImageMeta, ImageMode, ImageProfile, LikeEntry,
    PostManifest, PostReactions, ReactionKind, UserTimeline,
};
use moli_core::state::{
    AccountState, BlockedUser, FollowedUser, MAX_FAVORITES, MAX_TIMELINE_POSTS, NodeEvent, NodeStatus,
    OwnedReactionRecord, REHYDRATE_FAVORITE_LIMIT, REHYDRATE_INTERVAL_SECS, REHYDRATE_OWNED_LIMIT,
    UiPost, export_account_backup, import_account_backup,
};
use tauri::{Emitter, Manager, State};
use tokio::sync::{RwLock, broadcast};
use tracing::{error, info, warn};
use uuid::Uuid;
use veilid_core::{
    CRYPTO_KIND_VLD0, DHTSchema, KeyPair, RecordKey, RouteId, RoutingContext, Target, VeilidAPI,
    VeilidConfig, VeilidUpdate, api_startup,
};

struct AppRuntimeState {
    account: AccountState,
    attachment_state: String,
    public_internet_ready: bool,
    route_id: Option<RouteId>,
    route_blob_b64: Option<String>,
}

pub struct MoliNode {
    pub api: VeilidAPI,
    pub routing_context: RoutingContext,
    state_path: PathBuf,
    images_dir: PathBuf,
    state: Arc<RwLock<AppRuntimeState>>,
    chunk_store: Arc<RwLock<HashMap<String, Vec<Vec<u8>>>>>,
    posts: Arc<RwLock<Vec<UiPost>>>,
    event_tx: broadcast::Sender<NodeEvent>,
}

struct NodeState(Arc<tokio::sync::RwLock<Option<Arc<MoliNode>>>>);

impl MoliNode {
    pub async fn start(default_name: String, data_dir: PathBuf) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data_dir).context("failed to create data_dir")?;
        set_private_dir_perms(&data_dir);
        let images_dir = data_dir.join("images");
        std::fs::create_dir_all(&images_dir).context("failed to create images_dir")?;
        set_private_dir_perms(&images_dir);
        let state_path = data_dir.join("moli_state.json");
        set_private_file_perms(&state_path);
        let persisted = load_persisted(&state_path, &default_name);

        let data_str = data_dir.to_string_lossy().to_string();
        let mut config = VeilidConfig::new(
            "moli-sns-app",
            "moli",
            "desktop",
            Some(&data_str),
            Some(&data_str),
        );
        config.network.protocol.udp.listen_address = ":0".to_string();
        config.network.protocol.tcp.listen_address = ":0".to_string();
        config.network.protocol.ws.listen = false;
        config.protected_store.always_use_insecure_storage = false;
        config.protected_store.allow_insecure_fallback = true;

        let (event_tx, _) = broadcast::channel(256);
        let (update_tx, mut update_rx) = tokio::sync::mpsc::unbounded_channel::<VeilidUpdate>();

        let update_callback = Arc::new(move |update: VeilidUpdate| {
            let _ = update_tx.send(update);
        });

        let api = api_startup(update_callback, config)
            .await
            .context("veilid api_startup failed")?;
        api.attach().await.context("veilid attach failed")?;
        let routing_context = api.routing_context()?;

        let cached_posts: Vec<UiPost> = persisted
            .cached_posts
            .iter()
            .take(MAX_TIMELINE_POSTS)
            .cloned()
            .collect();

        let node = Arc::new(Self {
            api,
            routing_context,
            state_path,
            images_dir,
            state: Arc::new(RwLock::new(AppRuntimeState {
                account: persisted,
                attachment_state: "Detached".to_string(),
                public_internet_ready: false,
                route_id: None,
                route_blob_b64: None,
            })),
            chunk_store: Arc::new(RwLock::new(HashMap::new())),
            posts: Arc::new(RwLock::new(cached_posts)),
            event_tx,
        });

        let node_clone = Arc::clone(&node);
        tokio::spawn(async move {
            while let Some(update) = update_rx.recv().await {
                node_clone.handle_update(update).await;
            }
        });

        let node_rehydrate = Arc::clone(&node);
        tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(std::time::Duration::from_secs(REHYDRATE_INTERVAL_SECS));
            interval.tick().await;
            loop {
                interval.tick().await;
                if node_rehydrate.state.read().await.public_internet_ready {
                    node_rehydrate.rehydrate_active_records().await;
                }
            }
        });

        let node_flush = Arc::clone(&node);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                if node_flush.state.read().await.public_internet_ready {
                    node_flush.flush_pending_reactions().await;
                }
            }
        });

        Ok(node)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<NodeEvent> {
        self.event_tx.subscribe()
    }

    async fn save_state(&self) {
        let mut account = self.state.read().await.account.clone();
        account.cached_posts = self
            .posts
            .read()
            .await
            .iter()
            .take(MAX_TIMELINE_POSTS)
            .cloned()
            .collect();

        if let Ok(json) = serde_json::to_string_pretty(&account) {
            if let Err(e) = write_private_file(&self.state_path, json.as_bytes()).await {
                warn!("failed to save state: {e}");
            }
        }
    }

    pub async fn status(&self) -> NodeStatus {
        let st = self.state.read().await;
        NodeStatus {
            author_name: st.account.author_name.clone(),
            bio: st.account.bio.clone(),
            avatar_png_b64: decode_avatar_jxl_b64(st.account.avatar_jxl_b64.as_deref()),
            attachment_state: st.attachment_state.clone(),
            public_internet_ready: st.public_internet_ready,
            route_ready: st.route_blob_b64.is_some(),
            timeline_key: st.account.timeline_key.clone(),
            node_id: Some(st.account.user_id.clone()),
            following: st.account.following.clone(),
            blocked_users: st.account.blocked_users.clone(),
            hidden_posts: st.account.hidden_posts.clone(),
        }
    }

    pub async fn list_posts(&self) -> Vec<UiPost> {
        self.posts.read().await.clone()
    }

    pub async fn list_favorites(&self) -> Vec<UiPost> {
        self.state.read().await.account.favorites.clone()
    }

    pub async fn read_image_b64(&self, filename: &str) -> Result<String> {
        let path = resolve_safe_image_path(&self.images_dir, filename)?;
        let bytes = tokio::fs::read(&path).await?;
        Ok(BASE64.encode(bytes))
    }

    async fn save_image_file(&self, filename: &str, png_bytes: &[u8]) -> String {
        let safe_name = sanitize_image_filename(filename);
        let path = self.images_dir.join(&safe_name);
        if let Err(e) = tokio::fs::write(&path, png_bytes).await {
            warn!("failed to cache image {safe_name}: {e}");
        }
        safe_name
    }

    async fn push_timeline_post(&self, post: UiPost) {
        let mut posts = self.posts.write().await;
        posts.retain(|p| p.manifest_key != post.manifest_key);
        posts.insert(0, post);
        if posts.len() > MAX_TIMELINE_POSTS {
            posts.truncate(MAX_TIMELINE_POSTS);
        }
    }

    async fn handle_update(self: &Arc<Self>, update: VeilidUpdate) {
        match update {
            VeilidUpdate::Attachment(att) => {
                let state_str = format!("{:?}", att.state);
                let ready = att.public_internet_ready;
                {
                    let mut st = self.state.write().await;
                    st.attachment_state = state_str;
                    st.public_internet_ready = ready;
                }
                if ready {
                    let node = Arc::clone(self);
                    tokio::spawn(async move {
                        if let Err(e) = node.ensure_private_route().await {
                            warn!("ensure_private_route failed: {e:#}");
                        }
                        let _ = node.sync_timeline_dht().await;
                        node.rehydrate_active_records().await;
                    });
                }
                let status = self.status().await;
                let _ = self.event_tx.send(NodeEvent::StatusChanged(status));
            }
            VeilidUpdate::RouteChange(rc) => {
                let dead = {
                    let st = self.state.read().await;
                    st.route_id
                        .as_ref()
                        .is_some_and(|rid| rc.dead_routes.contains(rid))
                };
                if dead {
                    {
                        let mut st = self.state.write().await;
                        st.route_id = None;
                        st.route_blob_b64 = None;
                    }
                    let node = Arc::clone(self);
                    tokio::spawn(async move {
                        if node.ensure_private_route().await.is_ok() {
                            let _ = node.sync_timeline_dht().await;
                        }
                    });
                }
            }
            VeilidUpdate::AppCall(call) => {
                let node = Arc::clone(self);
                tokio::spawn(async move {
                    node.handle_app_call(*call).await;
                });
            }
            _ => {}
        }
    }

    async fn ensure_private_route(&self) -> Result<()> {
        if self.state.read().await.route_blob_b64.is_some() {
            return Ok(());
        }
        let route_blob = self.api.new_private_route().await?;
        let blob_b64 = BASE64.encode(&route_blob.blob);
        {
            let mut st = self.state.write().await;
            st.route_id = Some(route_blob.route_id);
            st.route_blob_b64 = Some(blob_b64);
        }
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status));
        Ok(())
    }

    async fn handle_app_call(&self, call: veilid_core::VeilidAppCall) {
        let req: AppCallRequest = match serde_json::from_slice(call.message()) {
            Ok(r) => r,
            Err(_) => return,
        };

        let resp = match req {
            AppCallRequest::GetImageChunk {
                image_id,
                chunk_index,
            } => {
                let store = self.chunk_store.read().await;
                if let Some(chunks) = store.get(&image_id)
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
            } => match self
                .apply_reaction_to_owned_post(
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
            },
        };

        if let Ok(bytes) = serde_json::to_vec(&resp) {
            let _ = self.api.app_call_reply(call.id(), bytes).await;
        }
    }

    async fn apply_reaction_to_owned_post(
        &self,
        manifest_key: &str,
        sender_id: String,
        sender_name: String,
        sender_timeline_key: Option<String>,
        kind: ReactionKind,
    ) -> Result<PostReactions> {
        let owned = {
            let st = self.state.read().await;
            if let Some(ref tl_key) = sender_timeline_key {
                if st
                    .account
                    .blocked_users
                    .iter()
                    .any(|b| b.timeline_key == tl_key.trim())
                {
                    bail!("sender is blocked");
                }
            }
            st.account
                .owned_reactions
                .get(manifest_key)
                .cloned()
                .ok_or_else(|| anyhow!("post is not owned by this node"))?
        };

        let rkey = RecordKey::from_str(&owned.reactions_key)?;
        let owner_kp = KeyPair::from_str(&owned.reactions_owner)?;
        let _ = self
            .routing_context
            .open_dht_record(rkey.clone(), Some(owner_kp), None)
            .await?;

        let mut reactions = match self
            .routing_context
            .get_dht_value(rkey.clone(), 0, true)
            .await?
        {
            Some(val) if !val.data().is_empty() => {
                serde_json::from_slice::<PostReactions>(val.data()).unwrap_or_default()
            }
            _ => PostReactions::default(),
        };

        let safe_sender_id: String = sender_id.chars().take(128).collect();
        let safe_sender_name: String = sender_name.trim().chars().take(64).collect();
        let safe_sender_name = if safe_sender_name.is_empty() {
            "anonymous".to_string()
        } else {
            safe_sender_name
        };

        match kind {
            ReactionKind::ToggleLike => {
                if let Some(pos) = reactions.likes.iter().position(|l| l.sender_id == safe_sender_id) {
                    reactions.likes.remove(pos);
                } else {
                    reactions.likes.push(LikeEntry {
                        sender_id: safe_sender_id,
                        sender_name: safe_sender_name,
                        created_at: Utc::now().timestamp(),
                    });
                    if reactions.likes.len() > 500 {
                        let excess = reactions.likes.len() - 500;
                        reactions.likes.drain(0..excess);
                    }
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
                    sender_id: safe_sender_id,
                    sender_name: safe_sender_name,
                    sender_timeline_key,
                    text: clipped,
                    created_at: Utc::now().timestamp(),
                });
                if reactions.comments.len() > 200 {
                    let excess = reactions.comments.len() - 200;
                    reactions.comments.drain(0..excess);
                }
            }
        }

        self.routing_context
            .set_dht_value(rkey, 0, serde_json::to_vec(&reactions)?, None)
            .await?;

        {
            let mut posts = self.posts.write().await;
            if let Some(p) = posts.iter_mut().find(|p| p.manifest_key == manifest_key) {
                p.reactions = reactions.clone();
            }
        }
        {
            let mut st = self.state.write().await;
            if let Some(p) = st
                .account
                .favorites
                .iter_mut()
                .find(|p| p.manifest_key == manifest_key)
            {
                p.reactions = reactions.clone();
            }
        }
        self.save_state().await;

        let _ = self.event_tx.send(NodeEvent::ReactionsUpdated {
            manifest_key: manifest_key.to_string(),
            reactions: reactions.clone(),
        });

        Ok(reactions)
    }

    pub async fn update_profile(
        &self,
        author_name: String,
        bio: String,
        avatar_jxl: Option<Vec<u8>>,
        clear_avatar: bool,
    ) -> Result<NodeStatus> {
        let name = author_name.trim().to_string();
        if name.is_empty() {
            bail!("author_name cannot be empty");
        }

        let (ready, my_tl_key, new_avatar_png) = {
            let mut st = self.state.write().await;
            st.account.author_name = name.clone();
            st.account.bio = bio.trim().to_string();
            if clear_avatar {
                st.account.avatar_jxl_b64 = None;
            } else if let Some(bytes) = avatar_jxl
                && !bytes.is_empty()
            {
                st.account.avatar_jxl_b64 = Some(BASE64.encode(bytes));
            }
            let png = decode_avatar_jxl_b64(st.account.avatar_jxl_b64.as_deref());
            (
                st.public_internet_ready,
                st.account.timeline_key.clone(),
                png,
            )
        };

        if let Some(ref tl) = my_tl_key {
            let mut posts = self.posts.write().await;
            for p in posts.iter_mut() {
                if p.author_timeline_key.as_ref() == Some(tl) {
                    p.author_name = name.clone();
                    p.author_avatar_png_b64 = new_avatar_png.clone();
                }
            }
        }

        if ready {
            let _ = self.sync_timeline_dht().await;
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn publish_post(
        self: &Arc<Self>,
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
    ) -> Result<UiPost> {
        if !self.state.read().await.public_internet_ready {
            bail!("Veilid node is not attached to public internet yet");
        }
        let _ = self.ensure_private_route().await;
        let _ = self.ensure_timeline_record().await?;

        let thumb = build_encoded_image(
            ImageProfile::Thumb,
            thumb_w,
            thumb_h,
            parse_mode(&thumb_mode),
            thumb_jxl,
        );
        let main = build_encoded_image(
            ImageProfile::Main,
            main_w,
            main_h,
            parse_mode(&main_mode),
            main_jxl,
        );

        let thumb_png = decode_jxl_to_png(&thumb.jxl_bytes)?;
        let main_png = decode_jxl_to_png(&main.jxl_bytes)?;

        {
            self.chunk_store
                .write()
                .await
                .insert(main.meta.image_id.clone(), main.chunks.clone());
        }

        let mut main_meta = main.meta.clone();
        if main_meta.chunk_count >= 8 || store_in_dht {
            let subkey_cnt = u16::try_from(main_meta.chunk_count)?;
            let img_rec = self
                .routing_context
                .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(subkey_cnt)?, None)
                .await?;
            let img_key = img_rec.key();
            for (idx, chunk) in main.chunks.iter().enumerate() {
                self.routing_context
                    .set_dht_value(img_key.clone(), idx as u32, chunk.clone(), None)
                    .await?;
            }
            main_meta.dht_key = Some(img_key.to_string());
        }

        let reactions_rec = self
            .routing_context
            .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(1)?, None)
            .await?;
        let reactions_key = reactions_rec.key();
        let reactions_owner = reactions_rec
            .owner_keypair()
            .ok_or_else(|| anyhow!("missing reactions owner keypair"))?;
        let init_reactions = PostReactions::default();
        self.routing_context
            .set_dht_value(
                reactions_key.clone(),
                0,
                serde_json::to_vec(&init_reactions)?,
                None,
            )
            .await?;

        let (
            author_name,
            author_bio,
            author_avatar_jxl_b64,
            author_avatar_png_b64,
            author_timeline_key,
            route_blob_b64,
        ) = {
            let st = self.state.read().await;
            (
                st.account.author_name.clone(),
                st.account.bio.clone(),
                st.account.avatar_jxl_b64.clone(),
                decode_avatar_jxl_b64(st.account.avatar_jxl_b64.as_deref()),
                st.account.timeline_key.clone(),
                st.route_blob_b64.clone(),
            )
        };

        let post_id = Uuid::new_v4().to_string();
        let mut manifest = PostManifest {
            post_id: post_id.clone(),
            author_name: author_name.clone(),
            author_bio: author_bio.clone(),
            author_avatar_jxl_b64,
            author_timeline_key: author_timeline_key.clone(),
            text: text.clone(),
            created_at: Utc::now().timestamp(),
            thumb: thumb.meta.clone(),
            main: Some(main_meta.clone()),
            author_route_blob: route_blob_b64.clone(),
            reactions_dht_key: Some(reactions_key.to_string()),
            manifest_key: None,
        };

        let post_rec = self
            .routing_context
            .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(2)?, None)
            .await?;
        let post_key = post_rec.key();
        let post_key_str = post_key.to_string();
        manifest.manifest_key = Some(post_key_str.clone());

        self.routing_context
            .set_dht_value(post_key.clone(), 0, serde_json::to_vec(&manifest)?, None)
            .await?;
        self.routing_context
            .set_dht_value(post_key, 1, thumb.jxl_bytes.clone(), None)
            .await?;

        {
            let mut st = self.state.write().await;
            st.account.owned_reactions.insert(
                post_key_str.clone(),
                OwnedReactionRecord {
                    reactions_key: reactions_key.to_string(),
                    reactions_owner: reactions_owner.to_string(),
                    main_dht_key: main_meta.dht_key.clone(),
                },
            );
            st.account.timeline_posts.insert(0, post_key_str.clone());
        }
        self.sync_timeline_dht().await?;

        let thumb_file = self
            .save_image_file(&format!("thumb_{}.png", thumb.meta.image_id), &thumb_png)
            .await;
        let main_file = self
            .save_image_file(&format!("main_{}.png", main_meta.image_id), &main_png)
            .await;

        let transport = if main_meta.dht_key.is_some() {
            "DHT + PrivateRoute".to_string()
        } else {
            "PrivateRoute".to_string()
        };

        let ui_post = UiPost {
            post_id,
            manifest_key: post_key_str,
            author_name,
            author_bio,
            author_avatar_png_b64,
            author_timeline_key,
            author_route_blob: route_blob_b64,
            reactions_dht_key: Some(reactions_key.to_string()),
            main_dht_key: main_meta.dht_key.clone(),
            text,
            created_at: manifest.created_at,
            thumb_url: thumb_file,
            main_url: Some(main_file),
            thumb_png_b64: String::new(),
            main_png_b64: None,
            thumb_bytes: thumb.meta.total_bytes,
            main_bytes: Some(main_meta.total_bytes),
            main_chunk_count: main_meta.chunk_count,
            main_received_chunks: main_meta.chunk_count,
            main_mode: Some(format!("{:?}", main_meta.mode)),
            transport,
            is_complete: true,
            reactions: init_reactions,
        };

        self.push_timeline_post(ui_post.clone()).await;
        self.save_state().await;

        let _ = self.event_tx.send(NodeEvent::PostAdded {
            post: ui_post.clone(),
        });
        Ok(ui_post)
    }

    async fn ensure_timeline_record(&self) -> Result<RecordKey> {
        if let Some(ref k) = self.state.read().await.account.timeline_key {
            return RecordKey::from_str(k).map_err(|e| anyhow!("{e}"));
        }
        let rec = self
            .routing_context
            .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(1)?, None)
            .await?;
        let k = rec.key();
        let owner = rec.owner_keypair();
        {
            let mut st = self.state.write().await;
            st.account.timeline_key = Some(k.to_string());
            st.account.timeline_owner = owner.map(|kp| kp.to_string());
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status));
        Ok(k)
    }

    async fn sync_timeline_dht(&self) -> Result<()> {
        let (tl_key_str, tl_owner_str, timeline) = {
            let st = self.state.read().await;
            let Some(k) = st.account.timeline_key.clone() else {
                return Ok(());
            };
            let tl = UserTimeline {
                author_name: st.account.author_name.clone(),
                bio: st.account.bio.clone(),
                avatar_jxl_b64: st.account.avatar_jxl_b64.clone(),
                route_blob: st.route_blob_b64.clone(),
                post_keys: st.account.timeline_posts.clone(),
            };
            (k, st.account.timeline_owner.clone(), tl)
        };
        let rk = RecordKey::from_str(&tl_key_str)?;
        let owner = tl_owner_str.as_deref().and_then(|s| KeyPair::from_str(s).ok());
        let _ = self
            .routing_context
            .open_dht_record(rk.clone(), owner, None)
            .await?;
        self.routing_context
            .set_dht_value(rk, 0, serde_json::to_vec(&timeline)?, None)
            .await?;
        Ok(())
    }

    pub async fn follow_user(self: &Arc<Self>, timeline_key_str: &str) -> Result<FollowedUser> {
        let key_trimmed = timeline_key_str.trim().to_string();
        let record_key = RecordKey::from_str(&key_trimmed)
            .map_err(|e| anyhow!("invalid timeline RecordKey '{key_trimmed}': {e}"))?;

        let _ = self
            .routing_context
            .open_dht_record(record_key.clone(), None, None)
            .await?;
        let val = self
            .routing_context
            .get_dht_value(record_key, 0, true)
            .await?
            .ok_or_else(|| anyhow!("timeline record is empty"))?;
        let timeline: UserTimeline = serde_json::from_slice(val.data())?;

        let user = FollowedUser {
            timeline_key: key_trimmed.clone(),
            author_name: timeline.author_name.clone(),
            bio: timeline.bio.clone(),
            avatar_png_b64: decode_avatar_jxl_b64(timeline.avatar_jxl_b64.as_deref()),
            route_blob: timeline.route_blob.clone(),
        };

        {
            let mut st = self.state.write().await;
            st.account.following.retain(|u| u.timeline_key != key_trimmed);
            st.account.following.push(user.clone());
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status));

        for pk in timeline.post_keys.into_iter().take(10) {
            if let Err(e) = self.fetch_post_by_key(&pk).await {
                warn!("failed to fetch post {pk}: {e:#}");
            }
        }
        Ok(user)
    }

    pub async fn unfollow_user(&self, timeline_key_str: &str) -> Result<NodeStatus> {
        let key_trimmed = timeline_key_str.trim();
        {
            self.state
                .write()
                .await
                .account
                .following
                .retain(|u| u.timeline_key != key_trimmed);
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
    }

    pub async fn block_user(
        &self,
        timeline_key_str: &str,
        author_name: &str,
    ) -> Result<NodeStatus> {
        let key_trimmed = timeline_key_str.trim().to_string();
        if key_trimmed.is_empty() {
            bail!("timeline key is empty");
        }
        let favorites = {
            let mut st = self.state.write().await;
            st.account.following.retain(|u| u.timeline_key != key_trimmed);
            st.account
                .blocked_users
                .retain(|b| b.timeline_key != key_trimmed);
            st.account.blocked_users.push(BlockedUser {
                timeline_key: key_trimmed.clone(),
                author_name: author_name.chars().take(64).collect(),
                blocked_at: Utc::now().timestamp(),
            });
            st.account
                .favorites
                .retain(|p| p.author_timeline_key.as_deref() != Some(&key_trimmed));
            st.account.favorites.clone()
        };
        {
            let mut posts = self.posts.write().await;
            posts.retain(|p| p.author_timeline_key.as_deref() != Some(&key_trimmed));
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::FavoritesUpdated { favorites });
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
    }

    pub async fn unblock_user(&self, timeline_key_str: &str) -> Result<NodeStatus> {
        let key_trimmed = timeline_key_str.trim();
        {
            self.state
                .write()
                .await
                .account
                .blocked_users
                .retain(|b| b.timeline_key != key_trimmed);
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
    }

    pub async fn hide_post(&self, manifest_key: &str) -> Result<NodeStatus> {
        let key_trimmed = manifest_key.trim().to_string();
        if key_trimmed.is_empty() {
            bail!("manifest key is empty");
        }
        let favorites = {
            let mut st = self.state.write().await;
            if !st.account.hidden_posts.contains(&key_trimmed) {
                st.account.hidden_posts.push(key_trimmed.clone());
                if st.account.hidden_posts.len() > 500 {
                    let excess = st.account.hidden_posts.len() - 500;
                    st.account.hidden_posts.drain(0..excess);
                }
            }
            st.account
                .favorites
                .retain(|p| p.manifest_key != key_trimmed);
            st.account.favorites.clone()
        };
        {
            let mut posts = self.posts.write().await;
            posts.retain(|p| p.manifest_key != key_trimmed);
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::FavoritesUpdated { favorites });
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
    }

    pub async fn refresh_home_timeline(self: &Arc<Self>) -> Result<()> {
        let following = self.state.read().await.account.following.clone();
        for user in following {
            if let Ok(rk) = RecordKey::from_str(&user.timeline_key)
                && self.routing_context.open_dht_record(rk.clone(), None, None).await.is_ok()
                && let Ok(Some(val)) = self.routing_context.get_dht_value(rk, 0, true).await
                && let Ok(tl) = serde_json::from_slice::<UserTimeline>(val.data())
            {
                for pk in tl.post_keys.into_iter().take(10) {
                    let _ = self.fetch_post_by_key(&pk).await;
                }
            }
        }
        self.flush_pending_reactions().await;
        Ok(())
    }

    async fn try_send_reaction_remote(
        &self,
        manifest_key: &str,
        sender_id: String,
        sender_name: String,
        sender_timeline_key: Option<String>,
        kind: ReactionKind,
    ) -> Result<PostReactions> {
        let (route_blob_b64, author_tl_key) = {
            let posts = self.posts.read().await;
            let p = posts
                .iter()
                .find(|p| p.manifest_key == manifest_key)
                .ok_or_else(|| anyhow!("post not found locally"))?;
            (p.author_route_blob.clone(), p.author_timeline_key.clone())
        };

        let mut candidate_blob = route_blob_b64;
        if let Some(tl_key) = &author_tl_key
            && let Ok(rk) = RecordKey::from_str(tl_key)
            && self.routing_context.open_dht_record(rk.clone(), None, None).await.is_ok()
            && let Ok(Some(val)) = self.routing_context.get_dht_value(rk, 0, true).await
            && let Ok(tl) = serde_json::from_slice::<UserTimeline>(val.data())
            && tl.route_blob.is_some()
        {
            candidate_blob = tl.route_blob;
        }

        let blob_b64 = candidate_blob
            .ok_or_else(|| anyhow!("author private route is not available"))?;
        let blob = BASE64.decode(blob_b64)?;
        let route_id = self.api.import_remote_private_route(blob)?;

        let req = AppCallRequest::SendReaction {
            manifest_key: manifest_key.to_string(),
            sender_id,
            sender_name,
            sender_timeline_key,
            kind,
        };
        let resp_bytes = self
            .routing_context
            .app_call(Target::RouteId(route_id), serde_json::to_vec(&req)?)
            .await?;

        let resp: AppCallResponse = serde_json::from_slice(&resp_bytes)?;
        match resp {
            AppCallResponse::ReactionAck { reactions } => Ok(reactions),
            AppCallResponse::ReactionRejected { reason } => bail!("rejected: {reason}"),
            _ => bail!("unexpected AppCallResponse"),
        }
    }

    pub async fn send_reaction(
        self: &Arc<Self>,
        manifest_key: &str,
        kind: ReactionKind,
    ) -> Result<PostReactions> {
        let (is_owned, sender_id, sender_name, sender_timeline_key) = {
            let st = self.state.read().await;
            (
                st.account.owned_reactions.contains_key(manifest_key),
                st.account.user_id.clone(),
                st.account.author_name.clone(),
                st.account.timeline_key.clone(),
            )
        };

        if is_owned {
            return self
                .apply_reaction_to_owned_post(
                    manifest_key,
                    sender_id,
                    sender_name,
                    sender_timeline_key,
                    kind,
                )
                .await;
        }

        match self
            .try_send_reaction_remote(
                manifest_key,
                sender_id.clone(),
                sender_name.clone(),
                sender_timeline_key.clone(),
                kind.clone(),
            )
            .await
        {
            Ok(reactions) => {
                {
                    let mut posts = self.posts.write().await;
                    if let Some(p) = posts.iter_mut().find(|p| p.manifest_key == manifest_key) {
                        p.reactions = reactions.clone();
                    }
                }
                self.save_state().await;
                let _ = self.event_tx.send(NodeEvent::ReactionsUpdated {
                    manifest_key: manifest_key.to_string(),
                    reactions: reactions.clone(),
                });
                Ok(reactions)
            }
            Err(err) => {
                // Queue for automatic retry when the author comes back online
                let now = chrono::Utc::now().timestamp();
                {
                    let mut st = self.state.write().await;
                    st.account.queue_pending_reaction(
                        manifest_key.to_string(),
                        kind.clone(),
                        now,
                    );
                }
                let updated = {
                    let mut posts = self.posts.write().await;
                    let Some(p) = posts.iter_mut().find(|p| p.manifest_key == manifest_key) else {
                        return Err(err);
                    };
                    match kind {
                        ReactionKind::ToggleLike => {
                            if let Some(pos) =
                                p.reactions.likes.iter().position(|l| l.sender_id == sender_id)
                            {
                                p.reactions.likes.remove(pos);
                            } else {
                                p.reactions.likes.push(moli_core::protocol::LikeEntry {
                                    sender_id,
                                    sender_name,
                                    created_at: now,
                                });
                            }
                        }
                        ReactionKind::Comment { text } => {
                            p.reactions.comments.push(moli_core::protocol::CommentEntry {
                                id: Uuid::new_v4().to_string(),
                                sender_id,
                                sender_name,
                                sender_timeline_key,
                                text,
                                created_at: now,
                            });
                        }
                    }
                    p.reactions.clone()
                };
                self.save_state().await;
                let _ = self.event_tx.send(NodeEvent::ReactionsUpdated {
                    manifest_key: manifest_key.to_string(),
                    reactions: updated.clone(),
                });
                warn!("queued offline reaction for {manifest_key}: {err:#}");
                Ok(updated)
            }
        }
    }

    pub async fn flush_pending_reactions(self: &Arc<Self>) {
        let now = chrono::Utc::now().timestamp();
        let (pending, sender_id, sender_name, sender_timeline_key) = {
            let mut st = self.state.write().await;
            st.account.prune_pending_reactions(now);
            if !st.public_internet_ready || st.account.pending_reactions.is_empty() {
                return;
            }
            (
                st.account.pending_reactions.clone(),
                st.account.user_id.clone(),
                st.account.author_name.clone(),
                st.account.timeline_key.clone(),
            )
        };

        let mut remaining = Vec::new();
        let mut changed = false;
        for item in pending {
            match self
                .try_send_reaction_remote(
                    &item.manifest_key,
                    sender_id.clone(),
                    sender_name.clone(),
                    sender_timeline_key.clone(),
                    item.kind.clone(),
                )
                .await
            {
                Ok(reactions) => {
                    changed = true;
                    {
                        let mut posts = self.posts.write().await;
                        if let Some(p) =
                            posts.iter_mut().find(|p| p.manifest_key == item.manifest_key)
                        {
                            p.reactions = reactions.clone();
                        }
                    }
                    let _ = self.event_tx.send(NodeEvent::ReactionsUpdated {
                        manifest_key: item.manifest_key.clone(),
                        reactions,
                    });
                }
                Err(_) => {
                    remaining.push(item);
                }
            }
        }

        if changed || remaining.len() != self.state.read().await.account.pending_reactions.len() {
            let mut st = self.state.write().await;
            st.account.pending_reactions = remaining;
            st.account.prune_pending_reactions(chrono::Utc::now().timestamp());
            drop(st);
            self.save_state().await;
        }
    }

    pub async fn toggle_favorite(&self, manifest_key: &str) -> Result<Vec<UiPost>> {
        let post_opt = self
            .posts
            .read()
            .await
            .iter()
            .find(|p| p.manifest_key == manifest_key)
            .cloned();

        let updated = {
            let mut st = self.state.write().await;
            if let Some(pos) = st
                .account
                .favorites
                .iter()
                .position(|p| p.manifest_key == manifest_key)
            {
                st.account.favorites.remove(pos);
            } else if let Some(post) = post_opt {
                st.account.favorites.insert(0, post);
                if st.account.favorites.len() > MAX_FAVORITES {
                    st.account.favorites.truncate(MAX_FAVORITES);
                }
            }
            st.account.favorites.clone()
        };
        self.save_state().await;
        let _ = self.event_tx.send(NodeEvent::FavoritesUpdated {
            favorites: updated.clone(),
        });
        Ok(updated)
    }

    pub async fn export_backup(&self) -> Result<String> {
        export_account_backup(&self.state.read().await.account)
    }

    pub async fn import_backup(&self, json_str: &str) -> Result<NodeStatus> {
        let imported = import_account_backup(json_str)?;
        let ready = {
            let mut st = self.state.write().await;
            st.account = imported;
            st.public_internet_ready
        };
        if ready {
            let _ = self.sync_timeline_dht().await;
            self.rehydrate_active_records().await;
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
    }

    pub async fn fetch_post_by_key(self: &Arc<Self>, key_str: &str) -> Result<UiPost> {
        let key_trimmed = key_str.trim().to_string();
        let record_key = RecordKey::from_str(&key_trimmed)
            .map_err(|e| anyhow!("invalid RecordKey '{key_trimmed}': {e}"))?;

        let _ = self
            .routing_context
            .open_dht_record(record_key.clone(), None, None)
            .await?;

        let manifest_val = self
            .routing_context
            .get_dht_value(record_key.clone(), 0, true)
            .await?
            .ok_or_else(|| anyhow!("post manifest subkey 0 is empty"))?;
        let manifest: PostManifest = serde_json::from_slice(manifest_val.data())?;

        let thumb_val = self
            .routing_context
            .get_dht_value(record_key, 1, true)
            .await?
            .ok_or_else(|| anyhow!("post thumb subkey 1 is empty"))?;
        let thumb_png = decode_jxl_to_png(thumb_val.data())?;

        let mut reactions = PostReactions::default();
        if let Some(ref rkey_str) = manifest.reactions_dht_key
            && let Ok(rkey) = RecordKey::from_str(rkey_str)
            && self.routing_context.open_dht_record(rkey.clone(), None, None).await.is_ok()
            && let Ok(Some(val)) = self.routing_context.get_dht_value(rkey, 0, true).await
            && let Ok(r) = serde_json::from_slice::<PostReactions>(val.data())
        {
            reactions = r;
        }

        let thumb_file = self
            .save_image_file(&format!("thumb_{}.png", manifest.thumb.image_id), &thumb_png)
            .await;

        let main_meta = manifest.main.clone();
        let existing_main_url = {
            let posts = self.posts.read().await;
            posts
                .iter()
                .find(|p| p.manifest_key == key_trimmed && p.is_complete)
                .and_then(|p| p.main_url.clone())
        };

        let ui_post = UiPost {
            post_id: manifest.post_id.clone(),
            manifest_key: key_trimmed.clone(),
            author_name: manifest.author_name.clone(),
            author_bio: manifest.author_bio.clone(),
            author_avatar_png_b64: decode_avatar_jxl_b64(
                manifest.author_avatar_jxl_b64.as_deref(),
            ),
            author_timeline_key: manifest.author_timeline_key.clone(),
            author_route_blob: manifest.author_route_blob.clone(),
            reactions_dht_key: manifest.reactions_dht_key.clone(),
            main_dht_key: main_meta.as_ref().and_then(|m| m.dht_key.clone()),
            text: manifest.text.clone(),
            created_at: manifest.created_at,
            thumb_url: thumb_file,
            main_url: existing_main_url.clone(),
            thumb_png_b64: String::new(),
            main_png_b64: None,
            thumb_bytes: manifest.thumb.total_bytes,
            main_bytes: main_meta.as_ref().map(|m| m.total_bytes),
            main_chunk_count: main_meta.as_ref().map(|m| m.chunk_count).unwrap_or(0),
            main_received_chunks: if existing_main_url.is_some() {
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
            is_complete: main_meta.is_none() || existing_main_url.is_some(),
            reactions,
        };

        self.push_timeline_post(ui_post.clone()).await;
        self.save_state().await;

        let _ = self.event_tx.send(NodeEvent::PostAdded {
            post: ui_post.clone(),
        });

        if existing_main_url.is_none()
            && let Some(meta) = main_meta
        {
            let node = Arc::clone(self);
            let post_id = manifest.post_id.clone();
            let route_blob = manifest.author_route_blob.clone();
            tokio::spawn(async move {
                if let Err(e) = node
                    .fetch_main_image_progressive(post_id, meta, route_blob)
                    .await
                {
                    error!("fetch_main_image_progressive failed: {e:#}");
                }
            });
        }

        Ok(ui_post)
    }

    async fn fetch_main_image_progressive(
        self: Arc<Self>,
        post_id: String,
        meta: ImageMeta,
        route_blob_b64: Option<String>,
    ) -> Result<()> {
        let mut decoder = ProgressiveJxlDecoder::new(&meta);

        if meta.chunk_count == 0 || meta.chunk_count > 256 {
            bail!("invalid chunk_count: {}", meta.chunk_count);
        }

        if let Some(dht_key_str) = &meta.dht_key {
            let img_key = RecordKey::from_str(dht_key_str)?;
            let _ = self
                .routing_context
                .open_dht_record(img_key.clone(), None, None)
                .await?;
            for idx in 0..meta.chunk_count {
                let mut chunk_data = None;
                let mut last_err = None;
                for attempt in 0..3 {
                    match self
                        .routing_context
                        .get_dht_value(img_key.clone(), idx as u32, true)
                        .await
                    {
                        Ok(Some(val)) => {
                            chunk_data = Some(val.data().to_vec());
                            break;
                        }
                        Ok(None) => {
                            last_err = Some(anyhow!("missing DHT chunk {idx}"));
                        }
                        Err(e) => {
                            last_err = Some(anyhow!("DHT chunk {idx} error: {e}"));
                        }
                    }
                    if attempt < 2 {
                        tokio::time::sleep(std::time::Duration::from_millis(800 * (attempt + 1))).await;
                    }
                }
                let data = match chunk_data {
                    Some(d) => d,
                    None => return Err(last_err.unwrap_or_else(|| anyhow!("missing DHT chunk {idx}"))),
                };
                self.emit_progressive_step(
                    &post_id,
                    &meta.image_id,
                    &mut decoder,
                    idx,
                    data,
                    "DHT",
                )
                .await?;
            }
            self.save_state().await;
            return Ok(());
        }

        let blob_b64 = route_blob_b64.ok_or_else(|| anyhow!("no route_blob"))?;
        let blob = BASE64.decode(blob_b64)?;
        let route_id = self.api.import_remote_private_route(blob)?;

        for idx in 0..meta.chunk_count {
            let req = AppCallRequest::GetImageChunk {
                image_id: meta.image_id.clone(),
                chunk_index: idx,
            };
            let req_bytes = serde_json::to_vec(&req)?;
            let mut chunk_data = None;
            let mut last_err = None;
            for attempt in 0..3 {
                match self
                    .routing_context
                    .app_call(Target::RouteId(route_id.clone()), req_bytes.clone())
                    .await
                {
                    Ok(resp_bytes) => match serde_json::from_slice::<AppCallResponse>(&resp_bytes) {
                        Ok(AppCallResponse::ImageChunk { data, .. }) => {
                            chunk_data = Some(data);
                            break;
                        }
                        Ok(_) => {
                            last_err = Some(anyhow!("chunk {idx} not found"));
                            break;
                        }
                        Err(e) => {
                            last_err = Some(anyhow!("chunk {idx} decode error: {e}"));
                        }
                    },
                    Err(e) => {
                        last_err = Some(anyhow!("chunk {idx} app_call error: {e}"));
                    }
                }
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(800 * (attempt + 1))).await;
                }
            }
            let data = match chunk_data {
                Some(d) => d,
                None => return Err(last_err.unwrap_or_else(|| anyhow!("chunk {idx} failed"))),
            };
            self.emit_progressive_step(
                &post_id,
                &meta.image_id,
                &mut decoder,
                idx,
                data,
                "PrivateRoute",
            )
            .await?;
        }
        self.save_state().await;
        Ok(())
    }

    async fn emit_progressive_step(
        &self,
        post_id: &str,
        image_id: &str,
        decoder: &mut ProgressiveJxlDecoder,
        chunk_index: usize,
        data: Vec<u8>,
        transport: &str,
    ) -> Result<()> {
        let step = decoder.push_chunk(chunk_index, data)?;
        let mut main_url = None;
        let png_b64 = if step.is_complete {
            if let Some(ref png) = step.png_bytes {
                main_url = Some(
                    self.save_image_file(&format!("main_{image_id}.png"), png)
                        .await,
                );
            }
            None
        } else {
            step.png_bytes.map(|b| BASE64.encode(b))
        };

        {
            let mut posts = self.posts.write().await;
            if let Some(p) = posts.iter_mut().find(|p| p.post_id == post_id) {
                p.main_received_chunks = step.received_count;
                if let Some(ref url) = main_url {
                    p.main_url = Some(url.clone());
                }
                p.is_complete = step.is_complete;
            }
        }
        if let Some(ref url) = main_url {
            let mut st = self.state.write().await;
            if let Some(p) = st.account.favorites.iter_mut().find(|p| p.post_id == post_id) {
                p.main_received_chunks = step.received_count;
                p.main_url = Some(url.clone());
                p.is_complete = step.is_complete;
            }
        }

        let _ = self.event_tx.send(NodeEvent::ImageProgress {
            post_id: post_id.to_string(),
            received_chunks: step.received_count,
            chunk_count: step.chunk_count,
            png_b64,
            main_url,
            is_complete: step.is_complete,
            transport: transport.to_string(),
        });
        Ok(())
    }

    pub async fn rehydrate_active_records(&self) {
        let mut keys_to_touch: Vec<(String, Option<KeyPair>)> = Vec::new();
        {
            let st = self.state.read().await;
            if let Some(ref tl) = st.account.timeline_key {
                let kp = st
                    .account
                    .timeline_owner
                    .as_deref()
                    .and_then(|s| KeyPair::from_str(s).ok());
                keys_to_touch.push((tl.clone(), kp));
            }
            for mk in st.account.timeline_posts.iter().take(REHYDRATE_OWNED_LIMIT) {
                keys_to_touch.push((mk.clone(), None));
                if let Some(owned) = st.account.owned_reactions.get(mk) {
                    let kp = KeyPair::from_str(&owned.reactions_owner).ok();
                    keys_to_touch.push((owned.reactions_key.clone(), kp));
                    if let Some(ref img) = owned.main_dht_key {
                        keys_to_touch.push((img.clone(), None));
                    }
                }
            }
            for fav in st.account.favorites.iter().take(REHYDRATE_FAVORITE_LIMIT) {
                keys_to_touch.push((fav.manifest_key.clone(), None));
                if let Some(ref rk) = fav.reactions_dht_key {
                    keys_to_touch.push((rk.clone(), None));
                }
                if let Some(ref mk) = fav.main_dht_key {
                    keys_to_touch.push((mk.clone(), None));
                }
            }
        }

        let mut touched = 0usize;
        for (key_str, owner) in keys_to_touch {
            if let Ok(rk) = RecordKey::from_str(&key_str)
                && self.routing_context.open_dht_record(rk, owner, None).await.is_ok()
            {
                touched += 1;
            }
        }
        if touched > 0 {
            info!("Rehydrated {touched} active DHT records");
        }
    }
}

fn decode_avatar_jxl_b64(b64: Option<&str>) -> Option<String> {
    let raw = b64?;
    let jxl = BASE64.decode(raw).ok()?;
    let png = decode_jxl_to_png(&jxl).ok()?;
    Some(BASE64.encode(png))
}

fn parse_mode(s: &str) -> ImageMode {
    if s.eq_ignore_ascii_case("modular") {
        ImageMode::Modular
    } else {
        ImageMode::VarDct
    }
}

fn load_persisted(path: &PathBuf, default_name: &str) -> AccountState {
    if let Ok(bytes) = std::fs::read(path)
        && let Ok(mut st) = serde_json::from_slice::<AccountState>(&bytes)
    {
        st.ensure_user_id(default_name);
        return st;
    }
    let mut st = AccountState::default();
    st.ensure_user_id(default_name);
    st
}

async fn get_node(state: &State<'_, NodeState>) -> Result<Arc<MoliNode>, String> {
    state
        .0
        .read()
        .await
        .clone()
        .ok_or_else(|| "Veilid node is still starting...".to_string())
}

#[tauri::command]
async fn get_status(state: State<'_, NodeState>) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    Ok(node.status().await)
}

#[tauri::command]
async fn list_posts(state: State<'_, NodeState>) -> Result<Vec<UiPost>, String> {
    let node = get_node(&state).await?;
    Ok(node.list_posts().await)
}

#[tauri::command]
async fn list_favorites(state: State<'_, NodeState>) -> Result<Vec<UiPost>, String> {
    let node = get_node(&state).await?;
    Ok(node.list_favorites().await)
}

#[tauri::command]
async fn read_image_b64(state: State<'_, NodeState>, filename: String) -> Result<String, String> {
    let node = get_node(&state).await?;
    node.read_image_b64(&filename)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn update_profile(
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
async fn publish_post(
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
async fn fetch_post_by_key(state: State<'_, NodeState>, key: String) -> Result<UiPost, String> {
    let node = get_node(&state).await?;
    node.fetch_post_by_key(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn follow_user(state: State<'_, NodeState>, key: String) -> Result<FollowedUser, String> {
    let node = get_node(&state).await?;
    node.follow_user(&key).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn unfollow_user(state: State<'_, NodeState>, key: String) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.unfollow_user(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn block_user(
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
async fn unblock_user(
    state: State<'_, NodeState>,
    timeline_key: String,
) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.unblock_user(&timeline_key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn hide_post(state: State<'_, NodeState>, manifest_key: String) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.hide_post(&manifest_key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn refresh_home(state: State<'_, NodeState>) -> Result<(), String> {
    let node = get_node(&state).await?;
    node.refresh_home_timeline()
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn send_reaction(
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
async fn toggle_favorite(state: State<'_, NodeState>, key: String) -> Result<Vec<UiPost>, String> {
    let node = get_node(&state).await?;
    node.toggle_favorite(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn export_backup(state: State<'_, NodeState>) -> Result<String, String> {
    let node = get_node(&state).await?;
    node.export_backup().await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn on_app_resume(state: State<'_, NodeState>) -> Result<(), String> {
    let node = get_node(&state).await?;
    if node.state.read().await.public_internet_ready {
        let _ = node.ensure_private_route().await;
        node.flush_pending_reactions().await;
    }
    Ok(())
}

#[tauri::command]
async fn import_backup(state: State<'_, NodeState>, json: String) -> Result<NodeStatus, String> {
    let node = get_node(&state).await?;
    node.import_backup(&json)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    validate_external_url(&url).map_err(|e| format!("{e:#}"))?;
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        std::process::Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("failed to open url: {e}"))?;
        return Ok(());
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
        let (vm, main_cls) = ANDROID_MAIN_ACTIVITY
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

#[cfg(target_os = "android")]
static ANDROID_MAIN_ACTIVITY: std::sync::OnceLock<(
    jni::JavaVM,
    jni::objects::Global<jni::objects::JClass<'static>>,
)> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_is_moli_1green_sns_MainActivity_initVeilidAndroid(
    mut env: jni::EnvUnowned<'_>,
    this: jni::objects::JObject<'_>,
    ctx: jni::objects::JObject<'_>,
) {
    let _ = env.with_env(|e| -> jni::errors::Result<()> {
        if ANDROID_MAIN_ACTIVITY.get().is_none() {
            let vm = e.get_java_vm()?;
            let cls = e.get_object_class(&this)?;
            let global_cls = e.new_global_ref(cls)?;
            let _ = ANDROID_MAIN_ACTIVITY.set((vm, global_cls));
        }
        Ok(())
    });
    veilid_core::veilid_core_setup_android(env, ctx);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "moli_app_lib=info,veilid_core=warn".into()),
        )
        .init();

    let node_holder = Arc::new(tokio::sync::RwLock::new(None));
    let holder_setup = Arc::clone(&node_holder);

    tauri::Builder::default()
        .manage(NodeState(node_holder))
        .setup(move |app| {
            let app_handle = app.handle().clone();
            let data_dir = std::env::var("MOLI_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    app.path()
                        .app_data_dir()
                        .unwrap_or_else(|_| PathBuf::from("./moli-data"))
                });
            let default_name =
                std::env::var("MOLI_NAME").unwrap_or_else(|_| "DesktopUser".to_string());

            tauri::async_runtime::spawn(async move {
                match MoliNode::start(default_name, data_dir).await {
                    Ok(node) => {
                        let mut rx = node.subscribe();
                        *holder_setup.write().await = Some(Arc::clone(&node));
                        let st = node.status().await;
                        let _ = app_handle.emit("moli-event", NodeEvent::StatusChanged(st));
                        while let Ok(ev) = rx.recv().await {
                            let _ = app_handle.emit("moli-event", ev);
                        }
                    }
                    Err(e) => {
                        error!("Failed to start MoliNode: {e:#}");
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            list_posts,
            list_favorites,
            read_image_b64,
            update_profile,
            publish_post,
            fetch_post_by_key,
            follow_user,
            unfollow_user,
            block_user,
            unblock_user,
            hide_post,
            refresh_home,
            send_reaction,
            toggle_favorite,
            export_backup,
            import_backup,
            on_app_resume,
            open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn set_private_dir_perms(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn set_private_file_perms(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

async fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let tmp_path = path.with_extension("json.tmp");
    tokio::fs::write(&tmp_path, bytes).await?;
    set_private_file_perms(&tmp_path);
    tokio::fs::rename(&tmp_path, path).await?;
    set_private_file_perms(path);
    Ok(())
}

fn validate_image_filename(filename: &str) -> Result<()> {
    if filename.is_empty() || filename.len() > 128 {
        bail!("invalid filename length");
    }
    if filename.starts_with('.') || filename.contains("..") {
        bail!("invalid filename");
    }
    if !filename.ends_with(".png") {
        bail!("only .png files are allowed");
    }
    if !filename
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        bail!("invalid filename characters");
    }
    let mut comps = std::path::Path::new(filename).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(()),
        _ => bail!("invalid filename path components"),
    }
}

fn sanitize_image_filename(filename: &str) -> String {
    let mut safe: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .replace("..", "_");
    while safe.starts_with('.') {
        safe.remove(0);
    }
    if !safe.ends_with(".png") {
        safe.push_str(".png");
    }
    if safe.len() > 120 || validate_image_filename(&safe).is_err() {
        format!("img_{}.png", Uuid::new_v4())
    } else {
        safe
    }
}

fn resolve_safe_image_path(images_dir: &std::path::Path, filename: &str) -> Result<PathBuf> {
    validate_image_filename(filename)?;
    let canon_dir = std::fs::canonicalize(images_dir).context("failed to canonicalize images_dir")?;
    let candidate = canon_dir.join(filename);
    let canon_target = std::fs::canonicalize(&candidate).context("image file not found")?;
    if !canon_target.starts_with(&canon_dir) {
        bail!("path traversal detected");
    }
    Ok(canon_target)
}

fn validate_external_url(url: &str) -> Result<()> {
    if url.is_empty() || url.len() > 2048 {
        bail!("invalid URL length");
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("URL contains forbidden whitespace or control characters");
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("mailto:") {
        let addr = rest.split('?').next().unwrap_or("");
        if !addr.is_empty() && addr.contains('@') && !addr.starts_with('@') && !addr.ends_with('@') {
            return Ok(());
        }
        bail!("invalid mailto address");
    }
    bail!("only http/https/mailto URLs are allowed");
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_filenames() {
        for bad in [
            "",
            ".",
            "..",
            ".hidden.png",
            "../moli_state.json",
            "../secret.png",
            "sub/dir.png",
            "sub\\dir.png",
            "/etc/passwd",
            "/tmp/test.png",
            "foo..bar.png",
            "moli_state.json",
            "image.png\0.txt",
            "image%2f.png",
        ] {
            assert!(
                validate_image_filename(bad).is_err(),
                "expected invalid filename to be rejected: {bad:?}"
            );
        }
        assert!(validate_image_filename("thumb_abc123-456.png").is_ok());
    }

    #[test]
    fn sanitize_always_produces_valid_png_name() {
        for raw in ["../../etc/passwd", ".env", "", "thumb_abc123.png", "a/b\\c"] {
            let clean = sanitize_image_filename(raw);
            assert!(
                validate_image_filename(&clean).is_ok(),
                "sanitized name {clean:?} from {raw:?} must be valid"
            );
        }
    }

    #[test]
    fn blocks_symlink_escape_outside_images_dir() {
        let base = std::env::temp_dir().join(format!("moli_sec_test_{}", Uuid::new_v4()));
        let images_dir = base.join("images");
        std::fs::create_dir_all(&images_dir).unwrap();
        let outside_file = base.join("secret.png");
        std::fs::write(&outside_file, b"secret").unwrap();
        let good_file = images_dir.join("ok_1.png");
        std::fs::write(&good_file, b"ok").unwrap();

        assert!(resolve_safe_image_path(&images_dir, "ok_1.png").is_ok());

        #[cfg(unix)]
        {
            let link_path = images_dir.join("escape.png");
            std::os::unix::fs::symlink(&outside_file, &link_path).unwrap();
            assert!(resolve_safe_image_path(&images_dir, "escape.png").is_err());
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn private_state_file_uses_0600_permissions() {
        let base = std::env::temp_dir().join(format!("moli_perm_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        set_private_dir_perms(&base);
        let state_file = base.join("moli_state.json");
        write_private_file(&state_file, b"{}").await.unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(&state_file).unwrap().permissions().mode() & 0o777;
            let dir_mode = std::fs::metadata(&base).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn validates_external_urls_strictly() {
        assert!(validate_external_url("https://github.com/moli-green/moli-sns/issues").is_ok());
        assert!(validate_external_url("mailto:moli_github@runbox.com?subject=Dewil%20Report").is_ok());
        for bad in [
            "",
            "mailto:",
            "mailto:notanemail",
            "mailto:@example.com",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "https://example.com/\nfoo",
            "https://example.com/ with space",
        ] {
            assert!(
                validate_external_url(bad).is_err(),
                "expected URL to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn tauri_conf_enforces_non_null_csp() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let csp = conf["app"]["security"]["csp"]
            .as_str()
            .expect("app.security.csp must be a non-null string");
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("object-src 'none'"));
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
    }
}
