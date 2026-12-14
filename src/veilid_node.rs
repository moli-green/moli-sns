use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use moli_core::jxl::{ProgressiveJxlDecoder, decode_jxl_to_png};
use moli_core::protocol::{
    AppCallRequest, AppCallResponse, CommentEntry, ImageMeta, ImageProfile, LikeEntry,
    PostManifest, PostReactions, ReactionKind, UserTimeline,
};
use moli_core::state::{
    AccountState, FollowedUser, MAX_FAVORITES, MAX_TIMELINE_POSTS, NodeEvent, NodeStatus,
    OwnedReactionRecord, REHYDRATE_FAVORITE_LIMIT, REHYDRATE_INTERVAL_SECS, REHYDRATE_OWNED_LIMIT,
    UiPost,
};
use tokio::sync::{RwLock, broadcast};
use tracing::{error, info, warn};
use uuid::Uuid;
use veilid_core::{
    CRYPTO_KIND_VLD0, DHTSchema, KeyPair, RecordKey, RouteId, RoutingContext, Target, VeilidAPI,
    VeilidConfig, VeilidUpdate, api_startup,
};

use crate::jxl::{CjxlCliEncoder, JxlEncoder, encode_avatar_jxl};

struct NodeRuntimeState {
    user_id: String,
    author_name: String,
    bio: String,
    avatar_jxl_b64: Option<String>,
    avatar_png_b64: Option<String>,
    attachment_state: String,
    public_internet_ready: bool,
    route_id: Option<RouteId>,
    route_blob_b64: Option<String>,
    timeline_key: Option<RecordKey>,
    timeline_owner: Option<KeyPair>,
    timeline_posts: Vec<String>,
    owned_reactions: HashMap<String, OwnedReactionRecord>,
    following: Vec<FollowedUser>,
}

pub struct MoliNode {
    pub api: VeilidAPI,
    pub routing_context: RoutingContext,
    state_path: PathBuf,
    images_dir: PathBuf,
    state: Arc<RwLock<NodeRuntimeState>>,
    chunk_store: Arc<RwLock<HashMap<String, Vec<Vec<u8>>>>>,
    posts: Arc<RwLock<Vec<UiPost>>>,
    favorites: Arc<RwLock<Vec<UiPost>>>,
    event_tx: broadcast::Sender<NodeEvent>,
}

impl MoliNode {
    pub async fn start(default_name: String, data_dir: String) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data_dir).context("failed to create data_dir")?;
        let images_dir = PathBuf::from(&data_dir).join("images");
        std::fs::create_dir_all(&images_dir).context("failed to create images_dir")?;
        let state_path = PathBuf::from(&data_dir).join("moli_state.json");
        let persisted = load_persisted(&state_path, &default_name);

        let timeline_key = persisted
            .timeline_key
            .as_deref()
            .and_then(|s| RecordKey::from_str(s).ok());
        let timeline_owner = persisted
            .timeline_owner
            .as_deref()
            .and_then(|s| KeyPair::from_str(s).ok());

        let mut config = VeilidConfig::new(
            "moli-sns",
            "moli",
            "prototype",
            Some(&data_dir),
            Some(&data_dir),
        );
        config.network.protocol.udp.listen_address = ":0".to_string();
        config.network.protocol.tcp.listen_address = ":0".to_string();
        config.network.protocol.ws.listen = false;
        // Avoid OS keychain prompts by storing secrets in the local data_dir
        config.protected_store.always_use_insecure_storage = true;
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

        let avatar_png_b64 = decode_avatar_jxl_b64(persisted.avatar_jxl_b64.as_deref());

        let cached_posts: Vec<UiPost> = persisted
            .cached_posts
            .into_iter()
            .take(MAX_TIMELINE_POSTS)
            .collect();
        let favorites: Vec<UiPost> = persisted
            .favorites
            .into_iter()
            .take(MAX_FAVORITES)
            .collect();

        let node = Arc::new(Self {
            api,
            routing_context,
            state_path,
            images_dir,
            state: Arc::new(RwLock::new(NodeRuntimeState {
                user_id: persisted.user_id,
                author_name: persisted.author_name,
                bio: persisted.bio,
                avatar_jxl_b64: persisted.avatar_jxl_b64,
                avatar_png_b64,
                attachment_state: "Detached".to_string(),
                public_internet_ready: false,
                route_id: None,
                route_blob_b64: None,
                timeline_key,
                timeline_owner,
                timeline_posts: persisted.timeline_posts,
                owned_reactions: persisted.owned_reactions,
                following: persisted.following,
            })),
            chunk_store: Arc::new(RwLock::new(HashMap::new())),
            posts: Arc::new(RwLock::new(cached_posts)),
            favorites: Arc::new(RwLock::new(favorites)),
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
            interval.tick().await; // skip immediate tick; attachment handles initial sync
            loop {
                interval.tick().await;
                if node_rehydrate.state.read().await.public_internet_ready {
                    node_rehydrate.rehydrate_active_records().await;
                }
            }
        });

        Ok(node)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<NodeEvent> {
        self.event_tx.subscribe()
    }

    async fn save_state(&self) {
        let st = self.state.read().await;
        let posts = self.posts.read().await;
        let favorites = self.favorites.read().await;
        let persisted = AccountState {
            user_id: st.user_id.clone(),
            author_name: st.author_name.clone(),
            bio: st.bio.clone(),
            avatar_jxl_b64: st.avatar_jxl_b64.clone(),
            timeline_key: st.timeline_key.as_ref().map(|k| k.to_string()),
            timeline_owner: st.timeline_owner.as_ref().map(|k| k.to_string()),
            timeline_posts: st.timeline_posts.clone(),
            owned_reactions: st.owned_reactions.clone(),
            following: st.following.clone(),
            cached_posts: posts.iter().take(MAX_TIMELINE_POSTS).cloned().collect(),
            favorites: favorites.iter().take(MAX_FAVORITES).cloned().collect(),
            pending_reactions: Vec::new(),
            blocked_users: Vec::new(),
            hidden_posts: Vec::new(),
        };
        drop(favorites);
        drop(posts);
        drop(st);

        if let Ok(json) = serde_json::to_string_pretty(&persisted)
            && let Err(e) = tokio::fs::write(&self.state_path, json).await
        {
            warn!("failed to save state: {e}");
        }
    }

    pub async fn status(&self) -> NodeStatus {
        let st = self.state.read().await;
        NodeStatus {
            author_name: st.author_name.clone(),
            bio: st.bio.clone(),
            avatar_png_b64: st.avatar_png_b64.clone(),
            attachment_state: st.attachment_state.clone(),
            public_internet_ready: st.public_internet_ready,
            route_ready: st.route_blob_b64.is_some(),
            timeline_key: st.timeline_key.as_ref().map(|k| k.to_string()),
            node_id: Some(st.user_id.clone()),
            following: st.following.clone(),
            blocked_users: Vec::new(),
            hidden_posts: Vec::new(),
            my_timeline_posts: Vec::new(),
        }
    }

    async fn my_node_id(&self) -> Option<String> {
        Some(self.state.read().await.user_id.clone())
    }

    pub async fn list_posts(&self) -> Vec<UiPost> {
        self.posts.read().await.clone()
    }

    pub async fn list_favorites(&self) -> Vec<UiPost> {
        self.favorites.read().await.clone()
    }

    pub async fn read_cached_image(&self, filename: &str) -> Result<Vec<u8>> {
        // Prevent directory traversal
        if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
            bail!("invalid image filename");
        }
        let path = self.images_dir.join(filename);
        tokio::fs::read(&path)
            .await
            .with_context(|| format!("cached image not found: {filename}"))
    }

    async fn save_image_file(&self, filename: &str, png_bytes: &[u8]) -> String {
        let path = self.images_dir.join(filename);
        if let Err(e) = tokio::fs::write(&path, png_bytes).await {
            warn!("failed to cache image {filename}: {e}");
        }
        format!("/api/images/{filename}")
    }

    async fn push_timeline_post(&self, post: UiPost) {
        let mut posts = self.posts.write().await;
        posts.retain(|p| p.manifest_key != post.manifest_key);
        posts.insert(0, post);
        if posts.len() > MAX_TIMELINE_POSTS {
            posts.truncate(MAX_TIMELINE_POSTS);
        }
    }

    pub async fn toggle_favorite(&self, manifest_key: &str) -> Result<Vec<UiPost>> {
        let updated = {
            let mut favs = self.favorites.write().await;
            if let Some(pos) = favs.iter().position(|p| p.manifest_key == manifest_key) {
                favs.remove(pos);
            } else {
                let post = self
                    .posts
                    .read()
                    .await
                    .iter()
                    .find(|p| p.manifest_key == manifest_key)
                    .cloned()
                    .ok_or_else(|| anyhow!("post not found in timeline"))?;
                favs.insert(0, post);
                if favs.len() > MAX_FAVORITES {
                    favs.truncate(MAX_FAVORITES);
                }
            }
            favs.clone()
        };
        self.save_state().await;
        let _ = self.event_tx.send(NodeEvent::FavoritesUpdated {
            favorites: updated.clone(),
        });
        Ok(updated)
    }

    pub async fn update_profile(
        &self,
        author_name: String,
        bio: String,
        avatar_bytes: Option<Vec<u8>>,
        clear_avatar: bool,
    ) -> Result<NodeStatus> {
        let name = author_name.trim().to_string();
        if name.is_empty() {
            bail!("author_name cannot be empty");
        }

        let new_avatar = if clear_avatar {
            Some((None, None))
        } else if let Some(raw) = avatar_bytes {
            let (jxl_b64, png_b64) = tokio::task::spawn_blocking(move || -> Result<_> {
                let jxl = encode_avatar_jxl(&raw)?;
                let png = decode_jxl_to_png(&jxl)?;
                Ok((BASE64.encode(jxl), BASE64.encode(png)))
            })
            .await??;
            Some((Some(jxl_b64), Some(png_b64)))
        } else {
            None
        };

        let my_tl_key = {
            let mut st = self.state.write().await;
            st.author_name = name.clone();
            st.bio = bio.trim().to_string();
            if let Some((jxl, png)) = new_avatar.clone() {
                st.avatar_jxl_b64 = jxl;
                st.avatar_png_b64 = png;
            }
            st.timeline_key.as_ref().map(|k| k.to_string())
        };

        if let Some((_, new_png)) = new_avatar {
            let mut posts = self.posts.write().await;
            for p in posts.iter_mut() {
                if p.author_timeline_key == my_tl_key && my_tl_key.is_some() {
                    p.author_avatar_png_b64 = new_png.clone();
                    p.author_name = name.clone();
                }
            }
        }

        if self.state.read().await.public_internet_ready {
            let _ = self.sync_timeline_dht().await;
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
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
        {
            let st = self.state.read().await;
            if st.route_blob_b64.is_some() {
                return Ok(());
            }
        }
        let route_blob = self.api.new_private_route().await?;
        let route_id = route_blob.route_id.clone();
        let blob_b64 = BASE64.encode(&route_blob.blob);
        {
            let mut st = self.state.write().await;
            st.route_id = Some(route_blob.route_id);
            st.route_blob_b64 = Some(blob_b64);
        }
        info!("Allocated private route: {}", route_id);
        let _ = self.event_tx.send(NodeEvent::Log {
            message: format!("Private Route ready: {}", route_id),
        });
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status));
        Ok(())
    }

    async fn handle_app_call(&self, call: veilid_core::VeilidAppCall) {
        let req: AppCallRequest = match serde_json::from_slice(call.message()) {
            Ok(r) => r,
            Err(e) => {
                warn!("invalid AppCall payload: {e}");
                return;
            }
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
            } => {
                match self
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
                }
            }
        };

        if let Ok(bytes) = serde_json::to_vec(&resp)
            && let Err(e) = self.api.app_call_reply(call.id(), bytes).await
        {
            warn!("app_call_reply failed: {e}");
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
        let owned = self
            .state
            .read()
            .await
            .owned_reactions
            .get(manifest_key)
            .cloned()
            .ok_or_else(|| anyhow!("post is not owned by this node"))?;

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

        match kind {
            ReactionKind::ToggleLike => {
                if let Some(pos) = reactions
                    .likes
                    .iter()
                    .position(|l| l.sender_id == sender_id)
                {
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
        self.routing_context
            .set_dht_value(rkey, 0, bytes, None)
            .await?;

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

    pub async fn publish_post(
        self: &Arc<Self>,
        text: String,
        raw_image_bytes: Vec<u8>,
        store_main_in_dht: bool,
    ) -> Result<UiPost> {
        let ready = self.state.read().await.public_internet_ready;
        if !ready {
            bail!("Veilid node is not attached to public internet yet");
        }
        let _ = self.ensure_private_route().await;
        let _ = self.ensure_timeline_record().await?;

        let (thumb, main) = tokio::task::spawn_blocking(move || -> Result<_> {
            let encoder = CjxlCliEncoder;
            let thumb = encoder.encode_profile(&raw_image_bytes, ImageProfile::Thumb)?;
            let main = encoder.encode_profile(&raw_image_bytes, ImageProfile::Main)?;
            Ok((thumb, main))
        })
        .await??;

        let thumb_png = decode_jxl_to_png(&thumb.jxl_bytes)?;
        let main_png = decode_jxl_to_png(&main.jxl_bytes)?;

        {
            let mut store = self.chunk_store.write().await;
            store.insert(main.meta.image_id.clone(), main.chunks.clone());
        }

        let mut main_meta = main.meta.clone();
        let use_dht_for_main = main_meta.chunk_count >= 8 || store_main_in_dht;
        if use_dht_for_main {
            let subkey_cnt = u16::try_from(main_meta.chunk_count)
                .context("main image chunk_count exceeds u16")?;
            let img_record = self
                .routing_context
                .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(subkey_cnt)?, None)
                .await
                .context("create_dht_record for main image failed")?;
            let img_key = img_record.key().clone();
            for (idx, chunk) in main.chunks.iter().enumerate() {
                self.routing_context
                    .set_dht_value(img_key.clone(), idx as u32, chunk.clone(), None)
                    .await
                    .with_context(|| format!("set_dht_value for main chunk {idx} failed"))?;
            }
            main_meta.dht_key = Some(img_key.to_string());
        }

        // Create dedicated DHT record for post reactions (likes & comments)
        let reactions_rec = self
            .routing_context
            .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(1)?, None)
            .await
            .context("create_dht_record for reactions failed")?;
        let reactions_key = reactions_rec.key().clone();
        let reactions_owner = reactions_rec
            .owner_keypair()
            .ok_or_else(|| anyhow!("missing owner_keypair on created reactions record"))?;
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
                st.author_name.clone(),
                st.bio.clone(),
                st.avatar_jxl_b64.clone(),
                st.avatar_png_b64.clone(),
                st.timeline_key.as_ref().map(|k| k.to_string()),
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

        let post_record = self
            .routing_context
            .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(2)?, None)
            .await
            .context("create_dht_record for post failed")?;
        let post_key = post_record.key().clone();
        let post_key_str = post_key.to_string();
        manifest.manifest_key = Some(post_key_str.clone());

        let manifest_json = serde_json::to_vec(&manifest)?;
        self.routing_context
            .set_dht_value(post_key.clone(), 0, manifest_json, None)
            .await
            .context("set_dht_value subkey 0 (manifest) failed")?;
        self.routing_context
            .set_dht_value(post_key, 1, thumb.jxl_bytes.clone(), None)
            .await
            .context("set_dht_value subkey 1 (thumb) failed")?;

        {
            let mut st = self.state.write().await;
            st.owned_reactions.insert(
                post_key_str.clone(),
                OwnedReactionRecord {
                    reactions_key: reactions_key.to_string(),
                    reactions_owner: reactions_owner.to_string(),
                    main_dht_key: main_meta.dht_key.clone(),
                },
            );
            st.timeline_posts.insert(0, post_key_str.clone());
        }
        self.sync_timeline_dht().await?;

        let thumb_url = self
            .save_image_file(&format!("thumb_{}.png", thumb.meta.image_id), &thumb_png)
            .await;
        let main_url = self
            .save_image_file(&format!("main_{}.png", main_meta.image_id), &main_png)
            .await;

        let transport = if main_meta.dht_key.is_some() {
            "DHT + PrivateRoute".to_string()
        } else {
            "PrivateRoute".to_string()
        };

        let ui_post = UiPost {
            post_id,
            manifest_key: post_key_str.clone(),
            author_name,
            reposted_by: None,
            author_bio,
            author_avatar_png_b64,
            author_timeline_key,
            author_route_blob: route_blob_b64,
            reactions_dht_key: Some(reactions_key.to_string()),
            main_dht_key: main_meta.dht_key.clone(),
            text,
            created_at: manifest.created_at,
            thumb_url,
            main_url: Some(main_url),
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
        let _ = self.event_tx.send(NodeEvent::Log {
            message: format!("Published post: {post_key_str}"),
        });

        Ok(ui_post)
    }

    async fn ensure_timeline_record(&self) -> Result<RecordKey> {
        {
            let st = self.state.read().await;
            if let Some(k) = &st.timeline_key {
                return Ok(k.clone());
            }
        }
        let rec = self
            .routing_context
            .create_dht_record(CRYPTO_KIND_VLD0, DHTSchema::dflt(1)?, None)
            .await?;
        let k = rec.key().clone();
        let owner = rec.owner_keypair();
        {
            let mut st = self.state.write().await;
            st.timeline_key = Some(k.clone());
            st.timeline_owner = owner;
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status));
        Ok(k)
    }

    async fn sync_timeline_dht(&self) -> Result<()> {
        let (timeline_key, timeline_owner, timeline) = {
            let st = self.state.read().await;
            let Some(k) = st.timeline_key.clone() else {
                return Ok(());
            };
            let tl = UserTimeline {
                author_name: st.author_name.clone(),
                bio: st.bio.clone(),
                avatar_jxl_b64: st.avatar_jxl_b64.clone(),
                route_blob: st.route_blob_b64.clone(),
                post_keys: st.timeline_posts.clone(),
            };
            (k, st.timeline_owner.clone(), tl)
        };

        let _ = self
            .routing_context
            .open_dht_record(timeline_key.clone(), timeline_owner, None)
            .await?;
        let bytes = serde_json::to_vec(&timeline)?;
        self.routing_context
            .set_dht_value(timeline_key, 0, bytes, None)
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
            .await
            .context("open_dht_record for follow failed")?;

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
            st.following.retain(|u| u.timeline_key != key_trimmed);
            st.following.push(user.clone());
        }
        self.save_state().await;

        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status));

        // Fetch recent posts from this user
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
            let mut st = self.state.write().await;
            st.following.retain(|u| u.timeline_key != key_trimmed);
        }
        self.save_state().await;
        let status = self.status().await;
        let _ = self.event_tx.send(NodeEvent::StatusChanged(status.clone()));
        Ok(status)
    }

    pub async fn refresh_home_timeline(self: &Arc<Self>) -> Result<Vec<UiPost>> {
        let following = self.state.read().await.following.clone();
        let mut newly_fetched = Vec::new();
        for user in following {
            if let Ok(posts) = self.fetch_timeline_by_key(&user.timeline_key).await {
                newly_fetched.extend(posts);
            }
        }

        // Also refresh reactions on known posts
        let keys: Vec<String> = self
            .posts
            .read()
            .await
            .iter()
            .map(|p| p.manifest_key.clone())
            .collect();
        for mk in keys {
            let _ = self.refresh_post_reactions(&mk).await;
        }

        Ok(newly_fetched)
    }

    pub async fn send_reaction(
        self: &Arc<Self>,
        manifest_key: &str,
        kind: ReactionKind,
    ) -> Result<PostReactions> {
        let is_owned = self
            .state
            .read()
            .await
            .owned_reactions
            .contains_key(manifest_key);

        let sender_id = self
            .my_node_id()
            .await
            .unwrap_or_else(|| "anonymous".to_string());
        let (sender_name, sender_timeline_key) = {
            let st = self.state.read().await;
            (
                st.author_name.clone(),
                st.timeline_key.as_ref().map(|k| k.to_string()),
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

        let (route_blob_b64, author_tl_key) = {
            let posts = self.posts.read().await;
            let p = posts
                .iter()
                .find(|p| p.manifest_key == manifest_key)
                .ok_or_else(|| anyhow!("post not found locally"))?;
            (p.author_route_blob.clone(), p.author_timeline_key.clone())
        };

        // Try current route_blob, or refresh from author's timeline DHT if available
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
        let req_bytes = serde_json::to_vec(&req)?;
        let resp_bytes = self
            .routing_context
            .app_call(Target::RouteId(route_id), req_bytes)
            .await
            .context("author node unreachable (offline or route expired)")?;

        let resp: AppCallResponse = serde_json::from_slice(&resp_bytes)?;
        match resp {
            AppCallResponse::ReactionAck { reactions } => {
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
            AppCallResponse::ReactionRejected { reason } => {
                bail!("reaction rejected by author: {reason}");
            }
            _ => bail!("unexpected AppCall response"),
        }
    }

    pub async fn refresh_post_reactions(&self, manifest_key: &str) -> Result<PostReactions> {
        let reactions_key = {
            let posts = self.posts.read().await;
            posts
                .iter()
                .find(|p| p.manifest_key == manifest_key)
                .and_then(|p| p.reactions_dht_key.clone())
        };
        let Some(rkey_str) = reactions_key else {
            return Ok(PostReactions::default());
        };
        let rkey = RecordKey::from_str(&rkey_str)?;
        let _ = self
            .routing_context
            .open_dht_record(rkey.clone(), None, None)
            .await?;
        let reactions = match self.routing_context.get_dht_value(rkey, 0, true).await? {
            Some(val) if !val.data().is_empty() => {
                serde_json::from_slice::<PostReactions>(val.data()).unwrap_or_default()
            }
            _ => PostReactions::default(),
        };

        {
            let mut posts = self.posts.write().await;
            if let Some(p) = posts.iter_mut().find(|p| p.manifest_key == manifest_key) {
                p.reactions = reactions.clone();
            }
        }
        let _ = self.event_tx.send(NodeEvent::ReactionsUpdated {
            manifest_key: manifest_key.to_string(),
            reactions: reactions.clone(),
        });
        Ok(reactions)
    }

    pub async fn fetch_post_by_key(self: &Arc<Self>, key_str: &str) -> Result<UiPost> {
        let key_trimmed = key_str.trim().to_string();
        let record_key = RecordKey::from_str(&key_trimmed)
            .map_err(|e| anyhow!("invalid RecordKey '{key_trimmed}': {e}"))?;

        let _ = self
            .routing_context
            .open_dht_record(record_key.clone(), None, None)
            .await
            .context("open_dht_record failed")?;

        let manifest_val = self
            .routing_context
            .get_dht_value(record_key.clone(), 0, true)
            .await?
            .ok_or_else(|| anyhow!("post manifest subkey 0 is empty"))?;
        let manifest: PostManifest = serde_json::from_slice(manifest_val.data())
            .context("failed to parse PostManifest")?;

        let thumb_val = self
            .routing_context
            .get_dht_value(record_key, 1, true)
            .await?
            .ok_or_else(|| anyhow!("post thumb subkey 1 is empty"))?;
        let thumb_png = decode_jxl_to_png(thumb_val.data())?;

        // Fetch current reactions if present
        let mut reactions = PostReactions::default();
        if let Some(ref rkey_str) = manifest.reactions_dht_key
            && let Ok(rkey) = RecordKey::from_str(rkey_str)
            && self
                .routing_context
                .open_dht_record(rkey.clone(), None, None)
                .await
                .is_ok()
            && let Ok(Some(val)) = self.routing_context.get_dht_value(rkey, 0, true).await
            && let Ok(r) = serde_json::from_slice::<PostReactions>(val.data())
        {
            reactions = r;
        }

        let thumb_url = self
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
            reposted_by: None,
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
            thumb_url,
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

    pub async fn fetch_timeline_by_key(self: &Arc<Self>, key_str: &str) -> Result<Vec<UiPost>> {
        let record_key = RecordKey::from_str(key_str.trim())
            .map_err(|e| anyhow!("invalid timeline RecordKey '{key_str}': {e}"))?;
        let _ = self
            .routing_context
            .open_dht_record(record_key.clone(), None, None)
            .await
            .context("open_dht_record for timeline failed")?;

        let val = self
            .routing_context
            .get_dht_value(record_key, 0, true)
            .await?
            .ok_or_else(|| anyhow!("timeline record is empty"))?;
        let timeline: UserTimeline = serde_json::from_slice(val.data())?;

        // Update followed user's profile info if we follow them
        {
            let mut st = self.state.write().await;
            if let Some(u) = st
                .following
                .iter_mut()
                .find(|u| u.timeline_key == key_str.trim())
            {
                u.author_name = timeline.author_name.clone();
                u.bio = timeline.bio.clone();
                u.avatar_png_b64 = decode_avatar_jxl_b64(timeline.avatar_jxl_b64.as_deref());
                u.route_blob = timeline.route_blob.clone();
            }
        }

        let mut fetched = Vec::new();
        for pk in timeline.post_keys.into_iter().take(10) {
            match self.fetch_post_by_key(&pk).await {
                Ok(p) => fetched.push(p),
                Err(e) => warn!("failed to fetch post {pk} from timeline: {e:#}"),
            }
        }
        Ok(fetched)
    }

    async fn fetch_main_image_progressive(
        self: Arc<Self>,
        post_id: String,
        meta: ImageMeta,
        route_blob_b64: Option<String>,
    ) -> Result<()> {
        let mut decoder = ProgressiveJxlDecoder::new(&meta);

        if let Some(dht_key_str) = &meta.dht_key {
            let img_key = RecordKey::from_str(dht_key_str)?;
            let _ = self
                .routing_context
                .open_dht_record(img_key.clone(), None, None)
                .await?;

            for idx in 0..meta.chunk_count {
                let val = self
                    .routing_context
                    .get_dht_value(img_key.clone(), idx as u32, true)
                    .await?
                    .ok_or_else(|| anyhow!("missing DHT chunk {idx}"))?;
                self.emit_progressive_step(
                    &post_id,
                    &meta.image_id,
                    &mut decoder,
                    idx,
                    val.data().to_vec(),
                    "DHT",
                )
                .await?;
            }
            self.save_state().await;
            return Ok(());
        }

        let Some(blob_b64) = route_blob_b64 else {
            bail!("neither dht_key nor author_route_blob is available");
        };
        let blob = BASE64.decode(blob_b64)?;
        let route_id = self.api.import_remote_private_route(blob)?;

        for idx in 0..meta.chunk_count {
            let req = AppCallRequest::GetImageChunk {
                image_id: meta.image_id.clone(),
                chunk_index: idx,
            };
            let req_bytes = serde_json::to_vec(&req)?;
            let resp_bytes = self
                .routing_context
                .app_call(Target::RouteId(route_id.clone()), req_bytes)
                .await
                .with_context(|| format!("app_call for chunk {idx} failed"))?;
            let resp: AppCallResponse = serde_json::from_slice(&resp_bytes)?;
            match resp {
                AppCallResponse::ImageChunk { data, .. } => {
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
                AppCallResponse::NotFound { .. } => {
                    bail!("remote node returned NotFound for chunk {idx}");
                }
                _ => bail!("unexpected AppCallResponse for chunk {idx}"),
            }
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
            let mut favs = self.favorites.write().await;
            if let Some(p) = favs.iter_mut().find(|p| p.post_id == post_id) {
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

    /// Rehydrate only recent owned posts and recent favorite posts to keep DHT alive without unbounded growth.
    pub async fn rehydrate_active_records(&self) {
        let mut keys_to_touch: Vec<(String, Option<KeyPair>)> = Vec::new();
        {
            let st = self.state.read().await;
            if let Some(ref tl) = st.timeline_key {
                keys_to_touch.push((tl.to_string(), st.timeline_owner.clone()));
            }
            for mk in st.timeline_posts.iter().take(REHYDRATE_OWNED_LIMIT) {
                keys_to_touch.push((mk.clone(), None));
                if let Some(owned) = st.owned_reactions.get(mk) {
                    let kp = KeyPair::from_str(&owned.reactions_owner).ok();
                    keys_to_touch.push((owned.reactions_key.clone(), kp));
                    if let Some(ref img_key) = owned.main_dht_key {
                        keys_to_touch.push((img_key.clone(), None));
                    }
                }
            }
        }
        {
            let favs = self.favorites.read().await;
            for fav in favs.iter().take(REHYDRATE_FAVORITE_LIMIT) {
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
