// Dev-only Tauri v2 mock for automated frontend E2E smoke tests (?e2e=1).
// Never bundled into production builds (injected only by vite.config.js with apply: 'serve').
(() => {
  const params = new URLSearchParams(window.location.search);
  const failRepostOnSecond = params.get('fail_repost_2nd') === '1';

  const PNG_1X1 =
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

  const state = {
    status: {
      author_name: 'Desktop User',
      bio: '',
      avatar_png_b64: null,
      attachment_state: 'AttachedGood',
      public_internet_ready: true,
      route_ready: true,
      timeline_key: 'VLD0:my_tl',
      node_id: 'VLD0:node1',
      following: [
        {
          timeline_key: 'VLD0:alice_tl',
          author_name: 'Alice',
          bio: '',
          avatar_png_b64: null,
          route_blob: null,
        },
      ],
      blocked_users: [],
      hidden_posts: [],
      my_timeline_posts: [],
    },
    posts: [
      {
        post_id: 'post1',
        manifest_key: 'VLD0:post1',
        author_name: 'Alice',
        reposted_by: null,
        author_bio: '',
        author_avatar_png_b64: null,
        author_timeline_key: 'VLD0:alice_tl',
        author_route_blob: null,
        reactions_dht_key: null,
        main_dht_key: null,
        text: 'Normal illustration post',
        created_at: 1700000100,
        thumb_url: '',
        main_url: null,
        thumb_png_b64: PNG_1X1,
        main_png_b64: null,
        thumb_bytes: 68,
        main_bytes: null,
        main_chunk_count: 0,
        main_received_chunks: 0,
        main_mode: null,
        transport: 'dht',
        is_complete: true,
        reactions: { likes: [], comments: [] },
      },
      {
        post_id: 'post2',
        manifest_key: 'VLD0:post2',
        author_name: '<img src=x onerror=window.__XSS=1>Bob',
        reposted_by: 'Alice',
        author_bio: '',
        author_avatar_png_b64: null,
        author_timeline_key: 'VLD0:bob_tl',
        author_route_blob: null,
        reactions_dht_key: null,
        main_dht_key: null,
        text: '<script>window.__XSS=2</script>Check <b>this</b>',
        created_at: 1700000200,
        thumb_url: '',
        main_url: null,
        thumb_png_b64: PNG_1X1,
        main_png_b64: null,
        thumb_bytes: 68,
        main_bytes: null,
        main_chunk_count: 0,
        main_received_chunks: 0,
        main_mode: null,
        transport: 'dht',
        is_complete: true,
        reactions: { likes: [], comments: [] },
      },
    ],
    favorites: [],
    repostCalls: 0,
    invoked: [],
    errors: [],
    listeners: new Map(),
    nextCbId: 1,
  };

  window.__E2E_STATE__ = state;

  window.addEventListener('error', (e) => {
    state.errors.push(String(e.message || e.error || 'error'));
    updateBadge();
  });
  window.addEventListener('unhandledrejection', (e) => {
    state.errors.push(String(e.reason || 'unhandledrejection'));
    updateBadge();
  });

  function emitTauriEvent(eventName, payload) {
    for (const entry of state.listeners.values()) {
      if (entry.event === eventName) {
        const cb = window[`_${entry.handler}`];
        if (typeof cb === 'function') {
          cb({ event: eventName, id: entry.id, payload });
        }
      }
    }
  }

  function clone(v) {
    return JSON.parse(JSON.stringify(v));
  }

  function updateBadge() {
    let el = document.getElementById('e2e-probe');
    if (!el && document.body) {
      el = document.createElement('div');
      el.id = 'e2e-probe';
      el.style.cssText = 'position:fixed;bottom:4px;left:4px;z-index:9999;font:11px monospace;background:#111;color:#0f0;padding:4px 8px;border-radius:4px;opacity:0.9;';
      document.body.appendChild(el);
    }
    if (el) {
      el.textContent = JSON.stringify({
        xss: window.__XSS || null,
        errors: state.errors.length,
        invoked: state.invoked.map((x) => x.cmd),
        favs: state.favorites.length,
        reposts: state.status.my_timeline_posts,
        blocked: state.status.blocked_users.map((b) => b.timeline_key),
      });
    }
  }

  window.__TAURI_INTERNALS__ = {
    metadata: {
      currentWindow: { label: 'main' },
      currentWebview: { label: 'main' },
    },
    transformCallback(cb) {
      const id = state.nextCbId++;
      window[`_${id}`] = cb;
      return id;
    },
    unregisterCallback(id) {
      delete window[`_${id}`];
    },
    async invoke(cmd, args = {}) {
      state.invoked.push({ cmd, args });
      if (cmd === 'plugin:event|listen') {
        const id = state.nextCbId++;
        state.listeners.set(id, { id, event: args.event, handler: args.handler });
        updateBadge();
        return id;
      }
      if (cmd === 'plugin:event|unlisten') {
        state.listeners.delete(args.eventId);
        return null;
      }
      if (cmd === 'get_status') {
        updateBadge();
        return clone(state.status);
      }
      if (cmd === 'list_posts') {
        updateBadge();
        return clone(state.posts);
      }
      if (cmd === 'list_favorites') {
        updateBadge();
        return clone(state.favorites);
      }
      if (cmd === 'refresh_home') {
        updateBadge();
        return null;
      }
      if (cmd === 'toggle_favorite') {
        const key = args.key;
        const idx = state.favorites.findIndex((x) => x.manifest_key === key);
        if (idx >= 0) state.favorites.splice(idx, 1);
        else {
          const p = state.posts.find((x) => x.manifest_key === key);
          if (p) state.favorites.push(p);
        }
        const updated = clone(state.favorites);
        emitTauriEvent('moli-event', { type: 'favorites_updated', favorites: updated });
        updateBadge();
        return updated;
      }
      if (cmd === 'toggle_repost') {
        state.repostCalls += 1;
        if (failRepostOnSecond && state.repostCalls >= 2) {
          updateBadge();
          throw new Error('Simulated repost failure');
        }
        const key = args.key;
        const list = state.status.my_timeline_posts;
        const idx = list.indexOf(key);
        if (idx >= 0) list.splice(idx, 1);
        else list.unshift(key);
        const st = clone(state.status);
        emitTauriEvent('moli-event', { type: 'status_changed', ...st });
        updateBadge();
        return st;
      }
      if (cmd === 'block_user') {
        state.status.blocked_users.push({
          timeline_key: args.timelineKey,
          author_name: args.authorName || '',
          blocked_at: 1700000300,
        });
        const st = clone(state.status);
        emitTauriEvent('moli-event', { type: 'status_changed', ...st });
        updateBadge();
        return st;
      }
      updateBadge();
      return null;
    },
  };

  window.addEventListener('DOMContentLoaded', updateBadge);
})();
