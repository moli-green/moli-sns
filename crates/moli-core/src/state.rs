use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocol::{PostReactions, ReactionKind};

pub const MAX_TIMELINE_POSTS: usize = 50;
pub const MAX_FAVORITES: usize = 50;
pub const MAX_PENDING_REACTIONS: usize = 50;
pub const PENDING_REACTION_TTL_SECS: i64 = 7 * 24 * 60 * 60;
pub const REHYDRATE_OWNED_LIMIT: usize = 20;
pub const REHYDRATE_FAVORITE_LIMIT: usize = 30;
pub const REHYDRATE_INTERVAL_SECS: u64 = 1800;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingReaction {
    pub manifest_key: String,
    pub kind: ReactionKind,
    pub queued_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockedUser {
    pub timeline_key: String,
    #[serde(default)]
    pub author_name: String,
    #[serde(default)]
    pub blocked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowedUser {
    pub timeline_key: String,
    pub author_name: String,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub avatar_png_b64: Option<String>,
    #[serde(default)]
    pub route_blob: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnedReactionRecord {
    pub reactions_key: String,
    pub reactions_owner: String,
    #[serde(default)]
    pub main_dht_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountState {
    #[serde(default)]
    pub user_id: String,
    pub author_name: String,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub avatar_jxl_b64: Option<String>,
    pub timeline_key: Option<String>,
    pub timeline_owner: Option<String>,
    #[serde(default)]
    pub timeline_posts: Vec<String>,
    #[serde(default)]
    pub owned_reactions: HashMap<String, OwnedReactionRecord>,
    #[serde(default)]
    pub following: Vec<FollowedUser>,
    #[serde(default)]
    pub cached_posts: Vec<UiPost>,
    #[serde(default)]
    pub favorites: Vec<UiPost>,
    #[serde(default)]
    pub pending_reactions: Vec<PendingReaction>,
    #[serde(default)]
    pub blocked_users: Vec<BlockedUser>,
    #[serde(default)]
    pub hidden_posts: Vec<String>,
}

impl AccountState {
    pub fn prune_pending_reactions(&mut self, now: i64) {
        self.pending_reactions
            .retain(|p| now - p.queued_at <= PENDING_REACTION_TTL_SECS);
        if self.pending_reactions.len() > MAX_PENDING_REACTIONS {
            let excess = self.pending_reactions.len() - MAX_PENDING_REACTIONS;
            self.pending_reactions.drain(0..excess);
        }
    }

    pub fn queue_pending_reaction(&mut self, manifest_key: String, kind: ReactionKind, now: i64) {
        if matches!(kind, ReactionKind::ToggleLike)
            && let Some(pos) = self.pending_reactions.iter().position(|p| {
                p.manifest_key == manifest_key && matches!(p.kind, ReactionKind::ToggleLike)
            })
        {
            self.pending_reactions.remove(pos);
            return;
        }
        self.pending_reactions.push(PendingReaction {
            manifest_key,
            kind,
            queued_at: now,
        });
        self.prune_pending_reactions(now);
    }
    pub fn ensure_user_id(&mut self, default_name: &str) {
        if self.user_id.is_empty() {
            self.user_id = Uuid::new_v4().to_string();
        }
        if self.author_name.is_empty() {
            self.author_name = default_name.to_string();
        }
    }

    /// Toggles a post manifest key in `timeline_posts` (used for reposting / unreposting).
    /// Returns `true` if added, `false` if removed.
    pub fn toggle_timeline_post(&mut self, manifest_key: &str) -> bool {
        if let Some(pos) = self.timeline_posts.iter().position(|k| k == manifest_key) {
            self.timeline_posts.remove(pos);
            false
        } else {
            self.timeline_posts.insert(0, manifest_key.to_string());
            if self.timeline_posts.len() > MAX_TIMELINE_POSTS {
                self.timeline_posts.truncate(MAX_TIMELINE_POSTS);
            }
            true
        }
    }

    /// Returns `true` if the given post author's timeline key is in `blocked_users`.
    pub fn is_author_blocked(&self, author_timeline_key: Option<&str>) -> bool {
        let Some(author_tl) = author_timeline_key else {
            return false;
        };
        self.blocked_users
            .iter()
            .any(|b| b.timeline_key == author_tl)
    }
}

/// Normalizes a user-pasted Veilid RecordKey by trimming whitespace and stripping
/// accidental leading `$` characters (e.g. X/Twitter Smart Cashtag `$VLD0:...`).
pub fn normalize_record_key(raw: &str) -> String {
    raw.trim().trim_start_matches('$').trim().to_string()
}

/// Computes the `reposted_by` display label for a post fetched via another user's timeline.
/// Returns `None` if the post's author matches the reposter or if the reposter name is empty.
pub fn resolve_reposted_by(
    author_timeline_key: Option<&str>,
    reposter: Option<(&str, &str)>,
) -> Option<String> {
    reposter.and_then(|(rep_tl, rep_name)| {
        if author_timeline_key != Some(rep_tl) && !rep_name.is_empty() {
            Some(rep_name.to_string())
        } else {
            None
        }
    })
}

/// Compact backup payload containing identity keys, profile, following, and owned records
/// (excluding heavy `cached_posts`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountBackup {
    pub version: u32,
    pub user_id: String,
    pub author_name: String,
    pub bio: String,
    pub avatar_jxl_b64: Option<String>,
    pub timeline_key: Option<String>,
    pub timeline_owner: Option<String>,
    pub timeline_posts: Vec<String>,
    pub owned_reactions: HashMap<String, OwnedReactionRecord>,
    pub following: Vec<FollowedUser>,
}

pub fn export_account_backup(state: &AccountState) -> Result<String> {
    let backup = AccountBackup {
        version: 1,
        user_id: state.user_id.clone(),
        author_name: state.author_name.clone(),
        bio: state.bio.clone(),
        avatar_jxl_b64: state.avatar_jxl_b64.clone(),
        timeline_key: state.timeline_key.clone(),
        timeline_owner: state.timeline_owner.clone(),
        timeline_posts: state.timeline_posts.clone(),
        owned_reactions: state.owned_reactions.clone(),
        following: state.following.clone(),
    };
    serde_json::to_string_pretty(&backup).context("failed to serialize account backup")
}

pub fn import_account_backup(json_str: &str) -> Result<AccountState> {
    let backup: AccountBackup =
        serde_json::from_str(json_str).context("invalid account backup JSON")?;
    Ok(AccountState {
        user_id: backup.user_id,
        author_name: backup.author_name,
        bio: backup.bio,
        avatar_jxl_b64: backup.avatar_jxl_b64,
        timeline_key: backup.timeline_key,
        timeline_owner: backup.timeline_owner,
        timeline_posts: backup.timeline_posts,
        owned_reactions: backup.owned_reactions,
        following: backup.following,
        cached_posts: Vec::new(),
        favorites: Vec::new(),
        pending_reactions: Vec::new(),
        blocked_users: Vec::new(),
        hidden_posts: Vec::new(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeStatus {
    pub author_name: String,
    pub bio: String,
    #[serde(default)]
    pub avatar_png_b64: Option<String>,
    pub attachment_state: String,
    pub public_internet_ready: bool,
    pub route_ready: bool,
    pub timeline_key: Option<String>,
    pub node_id: Option<String>,
    pub following: Vec<FollowedUser>,
    #[serde(default)]
    pub blocked_users: Vec<BlockedUser>,
    #[serde(default)]
    pub hidden_posts: Vec<String>,
    #[serde(default)]
    pub my_timeline_posts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiPost {
    pub post_id: String,
    pub manifest_key: String,
    pub author_name: String,
    #[serde(default)]
    pub reposted_by: Option<String>,
    #[serde(default)]
    pub author_bio: String,
    #[serde(default)]
    pub author_avatar_png_b64: Option<String>,
    #[serde(default)]
    pub author_timeline_key: Option<String>,
    #[serde(default)]
    pub author_route_blob: Option<String>,
    #[serde(default)]
    pub reactions_dht_key: Option<String>,
    #[serde(default)]
    pub main_dht_key: Option<String>,
    pub text: String,
    pub created_at: i64,
    #[serde(default)]
    pub thumb_url: String,
    #[serde(default)]
    pub main_url: Option<String>,
    #[serde(default)]
    pub thumb_png_b64: String,
    #[serde(default)]
    pub main_png_b64: Option<String>,
    pub thumb_bytes: usize,
    pub main_bytes: Option<usize>,
    pub main_chunk_count: usize,
    pub main_received_chunks: usize,
    pub main_mode: Option<String>,
    pub transport: String,
    pub is_complete: bool,
    #[serde(default)]
    pub reactions: PostReactions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeEvent {
    StatusChanged(NodeStatus),
    PostAdded {
        post: UiPost,
    },
    ImageProgress {
        post_id: String,
        received_chunks: usize,
        chunk_count: usize,
        png_b64: Option<String>,
        main_url: Option<String>,
        is_complete: bool,
        transport: String,
    },
    ReactionsUpdated {
        manifest_key: String,
        reactions: PostReactions,
    },
    FavoritesUpdated {
        favorites: Vec<UiPost>,
    },
    Log {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_legacy_ui_post_without_reposted_by() {
        let legacy_json = r#"{
            "post_id": "p1",
            "manifest_key": "VLD0:abc",
            "author_name": "Alice",
            "text": "hello",
            "created_at": 1700000000,
            "thumb_bytes": 123,
            "main_bytes": null,
            "main_chunk_count": 0,
            "main_received_chunks": 0,
            "main_mode": null,
            "transport": "dht",
            "is_complete": true
        }"#;
        let post: UiPost = serde_json::from_str(legacy_json).expect("legacy UiPost should parse");
        assert_eq!(post.post_id, "p1");
        assert_eq!(post.reposted_by, None);
        assert!(post.reactions.likes.is_empty());
    }

    #[test]
    fn deserializes_legacy_node_status_without_new_fields() {
        let legacy_json = r#"{
            "author_name": "Alice",
            "bio": "",
            "attachment_state": "AttachedGood",
            "public_internet_ready": true,
            "route_ready": true,
            "timeline_key": "VLD0:tl1",
            "node_id": null,
            "following": []
        }"#;
        let st: NodeStatus =
            serde_json::from_str(legacy_json).expect("legacy NodeStatus should parse");
        assert!(st.my_timeline_posts.is_empty());
        assert!(st.blocked_users.is_empty());
        assert!(st.hidden_posts.is_empty());
    }

    #[test]
    fn toggle_timeline_post_adds_removes_and_caps() {
        let mut acc = AccountState::default();
        assert!(acc.toggle_timeline_post("VLD0:post1"));
        assert_eq!(acc.timeline_posts, vec!["VLD0:post1"]);

        assert!(acc.toggle_timeline_post("VLD0:post2"));
        assert_eq!(acc.timeline_posts, vec!["VLD0:post2", "VLD0:post1"]);

        // Toggling existing key removes it
        assert!(!acc.toggle_timeline_post("VLD0:post1"));
        assert_eq!(acc.timeline_posts, vec!["VLD0:post2"]);

        // Enforce MAX_TIMELINE_POSTS cap
        for i in 0..(MAX_TIMELINE_POSTS + 10) {
            acc.toggle_timeline_post(&format!("VLD0:k{i}"));
        }
        assert_eq!(acc.timeline_posts.len(), MAX_TIMELINE_POSTS);
    }

    #[test]
    fn blocked_author_check_blocks_direct_and_reposted_posts() {
        let mut acc = AccountState::default();
        acc.blocked_users.push(BlockedUser {
            timeline_key: "VLD0:bad_author".to_string(),
            author_name: "Bad".to_string(),
            blocked_at: 100,
        });

        assert!(acc.is_author_blocked(Some("VLD0:bad_author")));
        assert!(!acc.is_author_blocked(Some("VLD0:good_author")));
        assert!(!acc.is_author_blocked(None));
    }

    #[test]
    fn resolve_reposted_by_handles_repost_and_self_post() {
        // Alice (tl_a) reposts Bob's (tl_b) post -> Some("Alice")
        assert_eq!(
            resolve_reposted_by(Some("VLD0:tl_b"), Some(("VLD0:tl_a", "Alice"))),
            Some("Alice".to_string())
        );
        // Bob's own post on Bob's timeline -> None
        assert_eq!(
            resolve_reposted_by(Some("VLD0:tl_b"), Some(("VLD0:tl_b", "Bob"))),
            None
        );
        // Empty reposter name -> None
        assert_eq!(
            resolve_reposted_by(Some("VLD0:tl_b"), Some(("VLD0:tl_a", ""))),
            None
        );
        // No reposter context -> None
        assert_eq!(resolve_reposted_by(Some("VLD0:tl_b"), None), None);
    }

    #[test]
    fn normalize_record_key_strips_cashtag_dollar_prefix() {
        assert_eq!(normalize_record_key("$VLD0:abc_123"), "VLD0:abc_123");
        assert_eq!(normalize_record_key("  $$VLD0:abc_123  "), "VLD0:abc_123");
        assert_eq!(normalize_record_key("VLD0:abc_123"), "VLD0:abc_123");
    }

    #[test]
    fn pending_reaction_toggle_like_cancels_out_and_prunes_expired() {
        let mut acc = AccountState::default();
        acc.queue_pending_reaction("VLD0:p1".into(), ReactionKind::ToggleLike, 1000);
        assert_eq!(acc.pending_reactions.len(), 1);
        // Second ToggleLike on same post cancels the first
        acc.queue_pending_reaction("VLD0:p1".into(), ReactionKind::ToggleLike, 1005);
        assert!(acc.pending_reactions.is_empty());

        // Expired entry gets pruned
        acc.queue_pending_reaction(
            "VLD0:old".into(),
            ReactionKind::Comment { text: "hi".into() },
            1000,
        );
        acc.prune_pending_reactions(1000 + PENDING_REACTION_TTL_SECS + 1);
        assert!(acc.pending_reactions.is_empty());
    }
}
