use serde::{Deserialize, Serialize};

pub const CHUNK_SIZE: usize = 30_720;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImageProfile {
    Thumb,
    Main,
    Orig,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImageMode {
    VarDct,
    Modular,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageMeta {
    /// BLAKE3 hash (hex) of the entire JXL binary
    pub image_id: String,
    pub profile: ImageProfile,
    pub width: u32,
    pub height: u32,
    pub total_bytes: usize,
    pub chunk_count: usize,
    pub mode: ImageMode,
    /// Set when the image chunks are stored in a Veilid DHT record
    pub dht_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostManifest {
    pub post_id: String,
    pub author_name: String,
    #[serde(default)]
    pub author_bio: String,
    #[serde(default)]
    pub author_avatar_jxl_b64: Option<String>,
    #[serde(default)]
    pub author_timeline_key: Option<String>,
    pub text: String,
    pub created_at: i64,
    pub thumb: ImageMeta,
    pub main: Option<ImageMeta>,
    /// Author's Private Route blob (base64) for fetching 2..=7 chunk main images and sending reactions
    pub author_route_blob: Option<String>,
    /// DHT record key storing PostReactions (likes & comments)
    #[serde(default)]
    pub reactions_dht_key: Option<String>,
    /// Populated after publishing to DHT
    #[serde(default)]
    pub manifest_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserTimeline {
    pub author_name: String,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub avatar_jxl_b64: Option<String>,
    pub route_blob: Option<String>,
    pub post_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LikeEntry {
    pub sender_id: String,
    pub sender_name: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentEntry {
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    #[serde(default)]
    pub sender_timeline_key: Option<String>,
    pub text: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PostReactions {
    pub likes: Vec<LikeEntry>,
    pub comments: Vec<CommentEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "reaction", rename_all = "snake_case")]
pub enum ReactionKind {
    ToggleLike,
    Comment { text: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppCallRequest {
    GetImageChunk {
        image_id: String,
        chunk_index: usize,
    },
    SendReaction {
        manifest_key: String,
        sender_id: String,
        sender_name: String,
        #[serde(default)]
        sender_timeline_key: Option<String>,
        kind: ReactionKind,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppCallResponse {
    ImageChunk {
        image_id: String,
        chunk_index: usize,
        data: Vec<u8>,
    },
    NotFound {
        image_id: String,
        chunk_index: usize,
    },
    ReactionAck {
        reactions: PostReactions,
    },
    ReactionRejected {
        reason: String,
    },
}
