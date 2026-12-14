use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use moli_core::state::UiPost;
use uuid::Uuid;

pub(crate) fn set_private_dir_perms(path: &std::path::Path) {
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

pub(crate) fn set_private_file_perms(path: &std::path::Path) {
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

pub(crate) async fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let tmp_path = path.with_extension("json.tmp");
    tokio::fs::write(&tmp_path, bytes).await?;
    set_private_file_perms(&tmp_path);
    tokio::fs::rename(&tmp_path, path).await?;
    set_private_file_perms(path);
    Ok(())
}

pub(crate) fn validate_image_filename(filename: &str) -> Result<()> {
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

pub(crate) fn sanitize_image_filename(filename: &str) -> String {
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

pub(crate) fn resolve_safe_image_path(images_dir: &std::path::Path, filename: &str) -> Result<PathBuf> {
    validate_image_filename(filename)?;
    let canon_dir = std::fs::canonicalize(images_dir).context("failed to canonicalize images_dir")?;
    let candidate = canon_dir.join(filename);
    let canon_target = std::fs::canonicalize(&candidate).context("image file not found")?;
    if !canon_target.starts_with(&canon_dir) {
        bail!("path traversal detected");
    }
    Ok(canon_target)
}

pub(crate) fn prune_orphaned_images(
    images_dir: &std::path::Path,
    cached_posts: &[UiPost],
    favorites: &[UiPost],
) -> usize {
    let mut keep = std::collections::HashSet::new();
    for p in cached_posts.iter().chain(favorites.iter()) {
        if !p.thumb_url.is_empty() {
            keep.insert(p.thumb_url.as_str());
        }
        if let Some(ref main_url) = p.main_url {
            keep.insert(main_url.as_str());
        }
    }
    let mut removed = 0usize;
    if let Ok(entries) = std::fs::read_dir(images_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && name.ends_with(".png")
                && !keep.contains(name)
                && std::fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

pub(crate) fn validate_external_url(url: &str) -> Result<()> {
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
    use moli_core::protocol::PostReactions;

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

    #[test]
    fn prunes_orphaned_images_safely() {
        let base = std::env::temp_dir().join(format!("moli_gc_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("keep_thumb.png"), b"t").unwrap();
        std::fs::write(base.join("keep_main.png"), b"m").unwrap();
        std::fs::write(base.join("orphan.png"), b"x").unwrap();

        let post = UiPost {
            post_id: "p1".into(),
            manifest_key: "k1".into(),
            author_name: "a".into(),
            reposted_by: None,
            author_bio: String::new(),
            author_avatar_png_b64: None,
            author_timeline_key: None,
            author_route_blob: None,
            reactions_dht_key: None,
            main_dht_key: None,
            text: String::new(),
            created_at: 0,
            thumb_url: "keep_thumb.png".into(),
            main_url: Some("keep_main.png".into()),
            thumb_png_b64: String::new(),
            main_png_b64: None,
            thumb_bytes: 1,
            main_bytes: Some(1),
            main_chunk_count: 1,
            main_received_chunks: 1,
            main_mode: None,
            transport: "DHT".into(),
            is_complete: true,
            reactions: PostReactions::default(),
        };

        let removed = prune_orphaned_images(&base, &[post], &[]);
        assert_eq!(removed, 1);
        assert!(base.join("keep_thumb.png").exists());
        assert!(base.join("keep_main.png").exists());
        assert!(!base.join("orphan.png").exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
