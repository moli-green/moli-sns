import { invoke, listen } from './wasm_bridge.js';
import jsQR from 'jsqr';
import { encodePostImages, encodeAvatarJxl } from './jxl_browser.js';
import { renderQrSvg } from './qr.js';
import { I18N, ICONS } from './i18n.js';

let currentLang = localStorage.getItem('moli_lang')
  || (navigator.language && navigator.language.toLowerCase().startsWith('ja') ? 'ja' : 'en');
if (!I18N[currentLang]) currentLang = 'en';

function t(key) {
  return (I18N[currentLang] && I18N[currentLang][key]) || I18N.en[key] || key;
}

function applyI18n() {
  document.documentElement.lang = currentLang;
  document.getElementById('lang-toggle-btn').textContent = currentLang === 'ja' ? '🌐 EN' : '🌐 日本語';
  document.querySelectorAll('[data-i18n]').forEach(el => {
    el.textContent = t(el.dataset.i18n);
  });
  document.querySelectorAll('[data-i18n-placeholder]').forEach(el => {
    el.placeholder = t(el.dataset.i18nPlaceholder);
  });
  if (currentStatus) updateStatusUI(currentStatus, true);
  else renderTimeline(true);
}

const postsMap = new Map();
const favoritesMap = new Map();
const imageCache = new Map();
let activeTab = 'home';
let mobileView = 'home'; // 'home' | 'compose' | 'favs' | 'settings'
const openComments = new Set();
const openMeta = new Set();
const revealedUntrusted = new Set();
let currentStatus = null;


const pendingPostsMap = new Map();
let backgroundRefreshInFlight = false;
let initialReadyRefreshDone = false;
let pendingUrlActionDone = false;

function normalizeKeyInput(raw) {
  return String(raw || '').trim().replace(/^\$+/, '').trim();
}

const initialUrlParams = new URLSearchParams(window.location.search);
const pendingUrlFollow = normalizeKeyInput(initialUrlParams.get('follow'));
const pendingUrlPost = normalizeKeyInput(initialUrlParams.get('post'));

async function handlePendingUrlParams(st) {
  if (pendingUrlActionDone) return;
  pendingUrlActionDone = true;
  if (!pendingUrlFollow && !pendingUrlPost) return;

  try {
    if (pendingUrlFollow && pendingUrlFollow.startsWith('VLD0:')) {
      const alreadyFollowing = (st.following || []).some(u => u.timeline_key === pendingUrlFollow);
      const isOwn = st.timeline_key && st.timeline_key === pendingUrlFollow;
      if (!alreadyFollowing && !isOwn) {
        showToast(currentLang === 'ja' ? 'タイムラインを自動フォロー中...' : 'Auto-following timeline...', false);
        await invoke('follow_user', { key: pendingUrlFollow });
        showToast(currentLang === 'ja' ? 'フォローしました！' : 'Followed!', false);
      }
      mobileView = 'home';
      updateMobileLayout();
    }
    if (pendingUrlPost && pendingUrlPost.startsWith('VLD0:')) {
      showToast(currentLang === 'ja' ? '投稿を取得中...' : 'Fetching post...', false);
      await invoke('fetch_post_by_key', { key: pendingUrlPost });
      mobileView = 'home';
      updateMobileLayout();
    }
  } catch (err) {
    showToast(err);
  } finally {
    if (window.history && window.history.replaceState) {
      window.history.replaceState({}, '', window.location.pathname);
    }
  }
}

function isTypingComment() {
  const el = document.activeElement;
  return !!(el && el.tagName === 'INPUT' && el.id && el.id.startsWith('cmt-'));
}

function updateNewPostsPill() {
  const pill = document.getElementById('new-posts-pill');
  if (!pill) return;
  const count = pendingPostsMap.size;
  if (count > 0 && activeTab === 'home') {
    pill.textContent = `${t('new_posts_available')} (${count})`;
    pill.style.display = 'block';
  } else {
    pill.style.display = 'none';
  }
}

function flushPendingPosts(scrollToTop = false) {
  if (pendingPostsMap.size > 0) {
    for (const [k, v] of pendingPostsMap.entries()) {
      postsMap.set(k, v);
    }
    pendingPostsMap.clear();
    updateNewPostsPill();
    renderTimeline();
  } else {
    updateNewPostsPill();
  }
  if (scrollToTop) {
    window.scrollTo({ top: 0, behavior: 'smooth' });
  }
}

function purgeBlockedPostsFromCache(tlKey) {
  if (!tlKey) return;
  for (const map of [postsMap, pendingPostsMap, favoritesMap]) {
    for (const [k, p] of map.entries()) {
      if (p.author_timeline_key === tlKey) map.delete(k);
    }
  }
  updateNewPostsPill();
}

async function runBackgroundRefresh() {
  if (backgroundRefreshInFlight || !currentStatus?.public_internet_ready) return;
  backgroundRefreshInFlight = true;
  try {
    await invoke('refresh_home');
  } catch (_) {} finally {
    backgroundRefreshInFlight = false;
  }
}

function syncSettingsCardPlacement() {
  const isMobile = window.matchMedia('(max-width: 880px)').matches;
  const cardProfile = document.getElementById('card-profile');
  const sidebar = document.getElementById('sidebar-col');
  const cardCompose = document.getElementById('card-compose');
  const slot = document.getElementById('settings-modal-slot');
  if (!cardProfile || !sidebar || !slot) return;
  if (isMobile) {
    document.getElementById('settings-modal').style.display = 'none';
    if (cardProfile.parentElement !== sidebar) {
      cardCompose.insertAdjacentElement('afterend', cardProfile);
    }
  } else if (cardProfile.parentElement !== slot) {
    slot.appendChild(cardProfile);
  }
}

function updateMobileLayout() {
  syncSettingsCardPlacement();
  const sidebar = document.getElementById('sidebar-col');
  const timelineCol = document.getElementById('timeline-col');
  const cardCompose = document.getElementById('card-compose');
  const cardProfile = document.getElementById('card-profile');
  const cardFollow = document.getElementById('card-follow');

  const showTimeline = mobileView === 'home' || mobileView === 'favs';
  timelineCol.classList.toggle('mobile-hidden', !showTimeline);
  sidebar.classList.toggle('mobile-hidden', showTimeline);
  cardCompose.classList.toggle('mobile-hidden', mobileView !== 'compose');
  cardProfile.classList.toggle('mobile-hidden', mobileView !== 'settings');
  cardFollow.classList.toggle('mobile-hidden', mobileView !== 'settings');

  document.querySelectorAll('#bottom-nav button').forEach(btn => {
    btn.classList.toggle('active', btn.dataset.nav === mobileView);
  });

  if (mobileView === 'home' || mobileView === 'favs') {
    activeTab = mobileView;
    document.getElementById('tab-home').classList.toggle('active', activeTab === 'home');
    document.getElementById('tab-favs').classList.toggle('active', activeTab === 'favs');
    renderTimeline();
  }
}

let toastTimer = null;
function showToast(msg, isError = true) {
  const el = document.getElementById('toast');
  if (!el) return;
  el.textContent = String(msg || '');
  el.className = 'toast' + (isError ? ' err' : '');
  el.style.display = 'block';
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { el.style.display = 'none'; }, 3500);
}

function escapeHtml(s) {
  return (s || '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}

function renderAvatarInner(name, pngB64) {
  if (pngB64) return `<img src="data:image/png;base64,${pngB64}" alt="avatar" />`;
  return escapeHtml((name || '?').slice(0, 1).toUpperCase());
}

function updatePostImageInDom(postId) {
  const article = document.getElementById('post-' + postId);
  if (!article) return false;
  const source = activeTab === 'favs' ? favoritesMap.values() : postsMap.values();
  const p = Array.from(source).find(x => x.post_id === postId);
  if (!p) return false;
  const imgSrc = resolvePostImageSrc(p);
  const wrap = article.querySelector('.post-img-wrap');
  if (wrap && imgSrc) {
    wrap.dataset.zoom = imgSrc;
    const existingImg = wrap.querySelector('img');
    if (existingImg) {
      if (existingImg.getAttribute('src') !== imgSrc) existingImg.src = imgSrc;
    } else {
      wrap.innerHTML = `<img src="${escapeHtml(imgSrc)}" loading="lazy" alt="illustration" />`;
    }
  }
  const meta = document.getElementById('meta-' + postId);
  if (meta) {
    const stage = p.is_complete
      ? 'Complete'
      : ((p.main_url || p.main_png_b64) ? `Progressive (${p.main_received_chunks}/${p.main_chunk_count})` : `Thumb (${p.main_received_chunks}/${p.main_chunk_count})`);
    const stageBadge = meta.querySelector('.badge');
    if (stageBadge) {
      stageBadge.textContent = stage;
      stageBadge.className = 'badge ' + (p.is_complete ? 'ok' : 'warn');
    }
  }
  return true;
}

async function ensureCachedImage(filename) {
  if (!filename || imageCache.has(filename)) return;
  imageCache.set(filename, null);
  try {
    const b64 = await invoke('read_image_b64', { filename });
    imageCache.set(filename, 'data:image/png;base64,' + b64);
    const affected = new Set();
    for (const map of [postsMap, favoritesMap]) {
      for (const p of map.values()) {
        if (p.main_url === filename || p.thumb_url === filename) {
          affected.add(p.post_id);
        }
      }
    }
    for (const pid of affected) {
      updatePostImageInDom(pid);
    }
  } catch (_) {}
}

function resolvePostImageSrc(p) {
  if (p.main_url) {
    if (imageCache.get(p.main_url)) return imageCache.get(p.main_url);
    ensureCachedImage(p.main_url);
  }
  if (p.main_png_b64) return 'data:image/png;base64,' + p.main_png_b64;
  if (p.thumb_url) {
    if (imageCache.get(p.thumb_url)) return imageCache.get(p.thumb_url);
    ensureCachedImage(p.thumb_url);
  }
  if (p.thumb_png_b64) return 'data:image/png;base64,' + p.thumb_png_b64;
  return '';
}

let lastFollowingJson = null;
let lastBlockedJson = null;
let lastHiddenJson = null;
let lastTimelineKey = null;

function updateStatusUI(st, forceTimeline = false) {
  currentStatus = st;
  document.getElementById('node-name').textContent = st.author_name;
  if (document.activeElement !== document.getElementById('prof-name')) {
    document.getElementById('prof-name').value = st.author_name || '';
  }
  if (document.activeElement !== document.getElementById('prof-bio')) {
    document.getElementById('prof-bio').value = st.bio || '';
  }
  if (!document.getElementById('prof-avatar').files.length) {
    document.getElementById('prof-avatar-preview').innerHTML = renderAvatarInner(st.author_name, st.avatar_png_b64);
  }
  document.getElementById('clear-avatar-btn').style.display = st.avatar_png_b64 ? 'inline-block' : 'none';

  const attText = st.attachment_state + (st.public_internet_ready ? t('ready_suffix') : '');
  const att = document.getElementById('att-badge');
  att.textContent = st.public_internet_ready ? '● Net' : '○ Net';
  att.title = attText;
  att.className = 'badge ' + (st.public_internet_ready ? 'ok' : 'warn');

  const postBtn = document.getElementById('post-btn');
  if (st.public_internet_ready) {
    postBtn.disabled = false;
    postBtn.textContent = t('post_btn');
  } else {
    postBtn.textContent = t('waiting_veilid');
  }

  const routeText = st.route_ready ? t('route_ready') : t('route_pending');
  const rb = document.getElementById('route-badge');
  rb.textContent = st.route_ready ? '● Route' : '○ Route';
  rb.title = routeText;
  rb.className = 'badge ' + (st.route_ready ? 'ok' : '');

  const netStatusEl = document.getElementById('settings-net-status');
  if (netStatusEl) {
    netStatusEl.textContent = `${attText} / ${routeText}`;
  }

  if (st.timeline_key) {
    document.getElementById('qr-tl-btn').style.display = 'inline-block';
  }

  const followingJson = JSON.stringify(st.following || []);
  const blockedJson = JSON.stringify(st.blocked_users || []);
  const hiddenJson = JSON.stringify(st.hidden_posts || []);
  const followingChanged = followingJson !== lastFollowingJson;
  const blockedChanged = blockedJson !== lastBlockedJson;
  const hiddenChanged = hiddenJson !== lastHiddenJson;
  const tlKeyChanged = st.timeline_key !== lastTimelineKey;
  lastFollowingJson = followingJson;
  lastBlockedJson = blockedJson;
  lastHiddenJson = hiddenJson;
  lastTimelineKey = st.timeline_key;

  if (forceTimeline || followingChanged) {
    renderFollowing(st.following || []);
  }
  if (forceTimeline || blockedChanged) {
    renderBlockedList(st.blocked_users || []);
  }
  if (forceTimeline || followingChanged || blockedChanged || hiddenChanged || tlKeyChanged) {
    renderTimeline(forceTimeline || followingChanged || blockedChanged);
  }
  syncRepostButtonsInDom();
  if (st.public_internet_ready && !initialReadyRefreshDone) {
    initialReadyRefreshDone = true;
    runBackgroundRefresh();
    handlePendingUrlParams(st);
  }
}

function renderBlockedList(list) {
  const el = document.getElementById('blocked-list');
  if (!list || list.length === 0) {
    el.innerHTML = '';
    return;
  }
  el.innerHTML = `<div class="hint" style="margin-bottom:6px; padding-top:8px; border-top:1px solid var(--border);">${t('blocked_title')}</div>` + list.map(b => `
    <div class="follow-item">
      <div style="font-weight:600; font-size:0.84rem;">${escapeHtml(b.author_name || b.timeline_key.slice(0, 14))}</div>
      <button class="secondary" data-unblock="${escapeHtml(b.timeline_key)}">${t('unblock')}</button>
    </div>
  `).join('');
}

function renderFollowing(list) {
  const el = document.getElementById('following-list');
  if (list.length === 0) {
    el.innerHTML = `<div class="hint">${t('no_following')}</div>`;
    return;
  }
  el.innerHTML = list.map(u => `
    <div class="follow-item">
      <div class="row">
        <div class="avatar">${renderAvatarInner(u.author_name, u.avatar_png_b64)}</div>
        <div>
          <div style="font-weight:600; font-size:0.88rem;">${escapeHtml(u.author_name)}</div>
          <div class="hint">${escapeHtml(u.bio || '')}</div>
        </div>
      </div>
      <button class="secondary" data-unfollow="${escapeHtml(u.timeline_key)}">${t('unfollow')}</button>
    </div>
  `).join('');
}

function isFollowing(tlKey) {
  if (!tlKey || !currentStatus) return false;
  if (currentStatus.timeline_key === tlKey) return true;
  return (currentStatus.following || []).some(u => u.timeline_key === tlKey);
}

function isBlockedUser(tlKey) {
  if (!tlKey || !currentStatus) return false;
  return (currentStatus.blocked_users || []).some(b => b.timeline_key === tlKey);
}

function isHiddenPost(manifestKey) {
  if (!manifestKey || !currentStatus) return false;
  return (currentStatus.hidden_posts || []).includes(manifestKey);
}

function isTrustedComment(c, post, myNodeId) {
  if (myNodeId && c.sender_id === myNodeId) return true;
  if (post.author_timeline_key && c.sender_timeline_key === post.author_timeline_key) return true;
  if (c.sender_timeline_key && isFollowing(c.sender_timeline_key)) return true;
  return false;
}

function renderCommentItem(c) {
  return `
    <div class="comment-item">
      <div class="comment-head">
        <strong>${escapeHtml(c.sender_name)}</strong>
        <span>${new Date(c.created_at * 1000).toLocaleTimeString()}</span>
      </div>
      <div>${escapeHtml(c.text)}</div>
    </div>
  `;
}

function renderCommentsSection(p, myNodeId) {
  const all = ((p.reactions && p.reactions.comments) || []).filter(c => !isBlockedUser(c.sender_timeline_key));
  if (all.length === 0) {
    return `<div class="hint" style="margin-bottom:8px;">${t('no_comments')}</div>`;
  }
  const trusted = all.filter(c => isTrustedComment(c, p, myNodeId));
  const untrusted = all.filter(c => !isTrustedComment(c, p, myNodeId));
  const revealed = revealedUntrusted.has(p.post_id);
  let html = trusted.map(renderCommentItem).join('');
  if (untrusted.length > 0) {
    if (revealed) {
      html += `<button class="secondary" style="margin:6px 0;" data-toggle-untrusted="${escapeHtml(p.post_id)}">${t('untrusted_hide')}</button>`;
      html += untrusted.map(renderCommentItem).join('');
    } else {
      const label = t('untrusted_show').replace('{n}', String(untrusted.length));
      html += `<button class="secondary" style="margin:6px 0; width:100%;" data-toggle-untrusted="${escapeHtml(p.post_id)}">${label}</button>`;
    }
  }
  return html;
}

function renderCommentsBox(p, myNodeId) {
  if (!openComments.has(p.post_id)) return '';
  const safePostId = escapeHtml(p.post_id);
  const safeManifestKey = escapeHtml(p.manifest_key);
  return `
    <div class="comments-box">
      ${renderCommentsSection(p, myNodeId)}
      <div class="row" style="margin-top:8px;">
        <input id="cmt-${safePostId}" type="text" placeholder="${t('comment_placeholder')}" style="margin:0" />
        <button data-send-cmt="${safeManifestKey}" data-post-id="${safePostId}">${t('send')}</button>
      </div>
    </div>
  `;
}

function updatePostComments(postId) {
  const wrap = document.getElementById('cmt-wrap-' + postId);
  if (!wrap) { renderTimeline(); return; }
  const source = activeTab === 'favs' ? favoritesMap.values() : postsMap.values();
  const post = Array.from(source).find(p => p.post_id === postId);
  if (!post) return;
  const myNodeId = currentStatus ? currentStatus.node_id : null;
  wrap.innerHTML = renderCommentsBox(post, myNodeId);
}

function renderPostArticleHtml(p, myNodeId) {
  const imgSrc = resolvePostImageSrc(p);
  const stage = p.is_complete
    ? 'Complete'
    : ((p.main_url || p.main_png_b64) ? `Progressive (${p.main_received_chunks}/${p.main_chunk_count})` : `Thumb (${p.main_received_chunks}/${p.main_chunk_count})`);
  const thumbKb = (p.thumb_bytes / 1024).toFixed(1);
  const mainKb = p.main_bytes ? (p.main_bytes / 1024).toFixed(1) : '-';
  const reactions = p.reactions || { likes: [], comments: [] };
  const likedByMe = myNodeId && reactions.likes.some(l => l.sender_id === myNodeId);
  const isFaved = favoritesMap.has(p.manifest_key);
  const isReposted = !!(currentStatus && (currentStatus.my_timeline_posts || []).includes(p.manifest_key));
  const canFollow = p.author_timeline_key && (!currentStatus || currentStatus.timeline_key !== p.author_timeline_key);
  const following = isFollowing(p.author_timeline_key);

  const safePostId = escapeHtml(p.post_id);
  const safeManifestKey = escapeHtml(p.manifest_key);
  const safeTlKey = escapeHtml(p.author_timeline_key);
  const repostBanner = p.reposted_by
    ? `<div class="repost-banner">${ICONS.repost}<span>${escapeHtml(t('reposted_by_label').replace('{name}', p.reposted_by))}</span></div>`
    : '';
  return `
    <article class="post" id="post-${safePostId}">
      ${repostBanner}
      <div class="post-head">
        <div class="author-wrap">
          <div class="avatar">${renderAvatarInner(p.author_name, p.author_avatar_png_b64)}</div>
          <div>
            <div class="post-author">${escapeHtml(p.author_name)}</div>
            <div class="hint">${new Date(p.created_at * 1000).toLocaleString()}</div>
          </div>
        </div>
        <div class="row">
          ${canFollow ? (following
            ? `<span class="badge ok">${t('following_badge')}</span>`
            : `<button class="secondary" data-follow="${safeTlKey}">${t('follow_plus')}</button>`) : ''}
          <button class="secondary" data-qr="${safeManifestKey}">${t('post_key')}</button>
        </div>
      </div>
      ${p.text ? `<div class="post-text">${escapeHtml(p.text)}</div>` : ''}
      <div class="post-img-wrap" data-zoom="${escapeHtml(imgSrc)}">
        ${imgSrc ? `<img src="${escapeHtml(imgSrc)}" alt="illustration" />` : `<span class="hint">${t('loading_img')}</span>`}
      </div>
      <div class="action-bar">
        <button class="secondary action-btn ${likedByMe ? 'liked' : ''}" data-like="${safeManifestKey}" aria-label="${t('like')}">
          ${likedByMe ? ICONS.heartFilled : ICONS.heart}<span>${reactions.likes.length}</span>
        </button>
        <button class="secondary action-btn" data-toggle-cmt="${safePostId}" aria-label="${t('comment')}">
          ${ICONS.comment}<span>${reactions.comments.length}</span>
        </button>
        <button class="secondary action-btn ${isFaved ? 'faved' : ''}" data-fav="${safeManifestKey}" aria-label="${t('fav')}">
          ${isFaved ? ICONS.starFilled : ICONS.star}
        </button>
        ${canFollow ? `<button class="secondary action-btn ${isReposted ? 'reposted' : ''}" data-repost="${safeManifestKey}" title="${t('repost')}" aria-label="${t('repost')}">${ICONS.repost}</button>` : ''}
        <span class="action-spacer"></span>
        ${canFollow ? `<button class="secondary action-btn" data-block="${safeTlKey}" data-author="${escapeHtml(p.author_name)}" title="Block" aria-label="Block">${ICONS.block}</button>` : ''}
        ${canFollow ? `<button class="secondary action-btn" data-report="${safeManifestKey}" data-tl="${safeTlKey}" data-author="${escapeHtml(p.author_name)}" title="Report" aria-label="Report">${ICONS.flag}</button>` : ''}
        <button class="secondary action-btn" data-toggle-meta="${safePostId}" title="Details" aria-label="Details">${ICONS.info}</button>
      </div>
      <div id="cmt-wrap-${safePostId}">${renderCommentsBox(p, myNodeId)}</div>
      <div class="meta-bar${openMeta.has(p.post_id) ? ' open' : ''}" id="meta-${safePostId}">
        <span class="badge ${p.is_complete ? 'ok' : 'warn'}">${escapeHtml(stage)}</span>
        <span class="badge">${escapeHtml(p.main_mode || '-')}</span>
        <span class="badge">Thumb ${thumbKb} KB</span>
        <span class="badge">Main ${mainKb} KB (${Number(p.main_chunk_count) || 0}ch)</span>
        <span class="badge">${escapeHtml(p.transport)}</span>
      </div>
    </article>
  `;
}

function renderTimeline(forceRebuild = false) {
  document.getElementById('fav-count').textContent = favoritesMap.size;
  const container = document.getElementById('timeline');
  const source = activeTab === 'favs' ? favoritesMap.values() : postsMap.values();
  const items = Array.from(source)
    .filter(p => !isBlockedUser(p.author_timeline_key) && !isHiddenPost(p.manifest_key))
    .sort((a, b) => b.created_at - a.created_at);
  if (items.length === 0) {
    const emptyMsg = activeTab === 'favs' ? t('empty_favs') : t('empty_home');
    container.dataset.tab = activeTab;
    container.innerHTML = `<div class="card hint">${emptyMsg}</div>`;
    return;
  }
  const myNodeId = currentStatus ? currentStatus.node_id : null;
  const canReuse = !forceRebuild && container.dataset.tab === activeTab;
  container.dataset.tab = activeTab;

  if (!canReuse) {
    container.innerHTML = items.map(p => renderPostArticleHtml(p, myNodeId)).join('');
    return;
  }

  const existingMap = new Map();
  container.querySelectorAll('article.post').forEach(el => existingMap.set(el.id, el));
  const desiredIds = items.map(p => 'post-' + p.post_id);
  const currentIds = Array.from(container.children).map(el => el.id);
  const sameOrder = desiredIds.length === currentIds.length && desiredIds.every((id, i) => id === currentIds[i]);
  if (sameOrder) {
    for (const p of items) {
      updatePostImageInDom(p.post_id);
    }
    syncFavoriteButtonsInDom();
    syncRepostButtonsInDom();
    return;
  }

  const frag = document.createDocumentFragment();
  for (const p of items) {
    const el = existingMap.get('post-' + p.post_id);
    if (el) {
      frag.appendChild(el);
    } else {
      const tmp = document.createElement('div');
      tmp.innerHTML = renderPostArticleHtml(p, myNodeId).trim();
      frag.appendChild(tmp.firstElementChild);
    }
  }
  container.replaceChildren(frag);
}

function syncFavoriteButtonsInDom() {
  document.querySelectorAll('[data-fav]').forEach(btn => {
    const isFaved = favoritesMap.has(btn.dataset.fav);
    btn.classList.toggle('faved', isFaved);
    btn.innerHTML = isFaved ? ICONS.starFilled : ICONS.star;
  });
}

function syncRepostButtonsInDom() {
  const myPosts = new Set((currentStatus && currentStatus.my_timeline_posts) || []);
  document.querySelectorAll('[data-repost]').forEach(btn => {
    btn.classList.toggle('reposted', myPosts.has(btn.dataset.repost));
  });
}

async function bootstrap() {
  await listen('moli-event', (event) => {
    const msg = event.payload;
    if (msg.type === 'status_changed') {
      updateStatusUI(msg);
    } else if (msg.type === 'post_added') {
      const p = msg.post;
      if (isBlockedUser(p.author_timeline_key) || isHiddenPost(p.manifest_key)) return;
      const isNew = !postsMap.has(p.manifest_key);
      const isMine = currentStatus && p.author_timeline_key === currentStatus.timeline_key;
      if (!isNew) {
        postsMap.set(p.manifest_key, p);
        updatePostImageInDom(p.post_id);
      } else if (!isMine && (window.scrollY >= 80 || isTypingComment())) {
        pendingPostsMap.set(p.manifest_key, p);
        updateNewPostsPill();
      } else {
        postsMap.set(p.manifest_key, p);
        if (!isTypingComment()) renderTimeline();
      }
    } else if (msg.type === 'image_progress') {
      for (const map of [postsMap, favoritesMap]) {
        for (const p of map.values()) {
          if (p.post_id === msg.post_id) {
            p.main_received_chunks = msg.received_chunks;
            p.is_complete = msg.is_complete;
            p.transport = msg.transport;
            if (msg.main_url) {
              p.main_url = msg.main_url;
              p.main_png_b64 = null;
            } else if (msg.png_b64) {
              p.main_png_b64 = msg.png_b64;
            }
          }
        }
      }
      if (!updatePostImageInDom(msg.post_id) && !isTypingComment()) {
        renderTimeline();
      }
    } else if (msg.type === 'reactions_updated') {
      let updatedPost = null;
      for (const map of [postsMap, favoritesMap]) {
        const p = map.get(msg.manifest_key);
        if (p) {
          p.reactions = msg.reactions;
          updatedPost = p;
        }
      }
      if (updatedPost && document.getElementById('post-' + updatedPost.post_id)) {
        const article = document.getElementById('post-' + updatedPost.post_id);
        const myNodeId = currentStatus ? currentStatus.node_id : null;
        const likedByMe = myNodeId && msg.reactions.likes.some(l => l.sender_id === myNodeId);
        const likeBtn = article.querySelector('[data-like]');
        if (likeBtn) {
          likeBtn.classList.toggle('liked', !!likedByMe);
          likeBtn.innerHTML = `${likedByMe ? ICONS.heartFilled : ICONS.heart}<span>${msg.reactions.likes.length}</span>`;
        }
        const cmtBtn = article.querySelector('[data-toggle-cmt]');
        if (cmtBtn) {
          cmtBtn.innerHTML = `${ICONS.comment}<span>${msg.reactions.comments.length}</span>`;
        }
        updatePostComments(updatedPost.post_id);
      } else {
        if (!isTypingComment()) renderTimeline();
      }
    } else if (msg.type === 'favorites_updated') {
      favoritesMap.clear();
      msg.favorites.forEach(p => favoritesMap.set(p.manifest_key, p));
      document.getElementById('fav-count').textContent = favoritesMap.size;
      syncFavoriteButtonsInDom();
      if (activeTab === 'favs' && !isTypingComment()) renderTimeline();
    }
  });

  // Wait briefly until VeilidNode finishes starting
  for (let i = 0; i < 30; i++) {
    try {
      const [st, posts, favs] = await Promise.all([
        invoke('get_status'),
        invoke('list_posts'),
        invoke('list_favorites'),
      ]);
      posts.forEach(p => postsMap.set(p.manifest_key, p));
      favs.forEach(p => favoritesMap.set(p.manifest_key, p));
      updateStatusUI(st, true);
      break;
    } catch (_) {
      await new Promise(r => setTimeout(r, 300));
    }
  }
}

document.getElementById('post-image').addEventListener('change', (e) => {
  const box = document.getElementById('preview-box');
  const img = document.getElementById('preview-img');
  if (e.target.files?.[0]) {
    img.src = URL.createObjectURL(e.target.files[0]);
    box.style.display = 'block';
  } else {
    box.style.display = 'none';
  }
});

document.getElementById('prof-avatar').addEventListener('change', (e) => {
  if (e.target.files?.[0]) {
    const url = URL.createObjectURL(e.target.files[0]);
    document.getElementById('prof-avatar-preview').innerHTML = `<img src="${url}" alt="preview" />`;
  }
});

document.getElementById('lang-toggle-btn').addEventListener('click', () => {
  currentLang = currentLang === 'ja' ? 'en' : 'ja';
  localStorage.setItem('moli_lang', currentLang);
  applyI18n();
});

document.getElementById('post-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const errEl = document.getElementById('post-err');
  const btn = document.getElementById('post-btn');
  errEl.textContent = '';
  btn.disabled = true;
  btn.textContent = t('encoding_jxl');
  try {
    const file = document.getElementById('post-image').files[0];
    const encoded = await encodePostImages(file);
    btn.textContent = t('publishing_dht');
    await invoke('publish_post', {
      text: document.getElementById('post-text').value,
      thumbJxl: encoded.thumb.bytes,
      thumbW: encoded.thumb.width,
      thumbH: encoded.thumb.height,
      thumbMode: encoded.thumb.mode,
      mainJxl: encoded.main.bytes,
      mainW: encoded.main.width,
      mainH: encoded.main.height,
      mainMode: encoded.main.mode,
      storeInDht: document.getElementById('store-dht').checked,
    });
    document.getElementById('post-text').value = '';
    document.getElementById('post-image').value = '';
    document.getElementById('preview-box').style.display = 'none';
    mobileView = 'home';
    updateMobileLayout();
  } catch (err) {
    errEl.textContent = String(err);
  } finally {
    btn.disabled = false;
    btn.textContent = t('post_btn');
  }
});

async function handleSaveProfile(clearAvatar) {
  const msg = document.getElementById('prof-msg');
  msg.textContent = t('saving');
  try {
    let avatarJxl = null;
    if (!clearAvatar) {
      const f = document.getElementById('prof-avatar').files[0];
      if (f) avatarJxl = await encodeAvatarJxl(f);
    }
    await invoke('update_profile', {
      authorName: document.getElementById('prof-name').value,
      bio: document.getElementById('prof-bio').value,
      avatarJxl,
      clearAvatar,
    });
    document.getElementById('prof-avatar').value = '';
    msg.textContent = t('saved');
    setTimeout(() => msg.textContent = '', 2000);
  } catch (err) {
    msg.textContent = String(err);
  }
}

document.getElementById('save-prof-btn').addEventListener('click', () => handleSaveProfile(false));
document.getElementById('clear-avatar-btn').addEventListener('click', () => handleSaveProfile(true));

document.getElementById('follow-btn').addEventListener('click', async () => {
  const errEl = document.getElementById('fetch-err');
  errEl.textContent = '';
  const key = normalizeKeyInput(document.getElementById('follow-key').value);
  if (!key) return;
  try {
    await invoke('follow_user', { key });
    document.getElementById('follow-key').value = '';
  } catch (err) {
    errEl.textContent = String(err);
  }
});

document.getElementById('fetch-post-btn').addEventListener('click', async () => {
  const errEl = document.getElementById('fetch-err');
  errEl.textContent = '';
  const key = normalizeKeyInput(document.getElementById('fetch-post-key').value);
  if (!key) return;
  try {
    await invoke('fetch_post_by_key', { key });
  } catch (err) {
    errEl.textContent = String(err);
  }
});

document.getElementById('tab-home').addEventListener('click', () => {
  mobileView = 'home';
  updateMobileLayout();
});

document.getElementById('tab-favs').addEventListener('click', () => {
  mobileView = 'favs';
  updateMobileLayout();
});

document.getElementById('bottom-nav').addEventListener('click', (e) => {
  const btn = e.target.closest('button[data-nav]');
  if (!btn) return;
  const targetNav = btn.dataset.nav;
  if (targetNav === 'home' && mobileView === 'home') {
    flushPendingPosts(true);
    runBackgroundRefresh();
    return;
  }
  mobileView = targetNav;
  updateMobileLayout();
  window.scrollTo({ top: 0, behavior: 'smooth' });
});

document.getElementById('new-posts-pill').addEventListener('click', () => {
  flushPendingPosts(true);
});

document.getElementById('desktop-settings-btn').addEventListener('click', () => {
  syncSettingsCardPlacement();
  document.getElementById('settings-modal').style.display = 'flex';
});
document.getElementById('settings-close-btn').addEventListener('click', () => {
  document.getElementById('settings-modal').style.display = 'none';
});
document.getElementById('settings-modal').addEventListener('click', (e) => {
  if (e.target === e.currentTarget) e.currentTarget.style.display = 'none';
});
window.addEventListener('resize', syncSettingsCardPlacement);

document.getElementById('refresh-btn').addEventListener('click', async (e) => {
  e.target.disabled = true;
  e.target.textContent = t('refreshing');
  try {
    await invoke('refresh_home');
    flushPendingPosts(false);
  } finally {
    e.target.disabled = false;
    e.target.textContent = t('refresh_btn');
  }
});

document.getElementById('following-list').addEventListener('click', (e) => {
  const k = e.target.dataset.unfollow;
  if (k) invoke('unfollow_user', { key: k });
});

document.getElementById('blocked-list').addEventListener('click', (e) => {
  const k = e.target.dataset.unblock;
  if (k) invoke('unblock_user', { timelineKey: k });
});

let blockTarget = null;
function closeBlockModal() {
  blockTarget = null;
  document.getElementById('block-modal').style.display = 'none';
}
document.getElementById('block-confirm-btn').addEventListener('click', async () => {
  if (!blockTarget) return;
  const target = blockTarget;
  closeBlockModal();
  try {
    await invoke('block_user', { timelineKey: target.tlKey, authorName: target.author || '' });
    purgeBlockedPostsFromCache(target.tlKey);
  } catch (err) { showToast(err); }
});
document.getElementById('block-cancel-btn').addEventListener('click', closeBlockModal);
document.getElementById('block-modal').addEventListener('click', (e) => {
  if (e.target === e.currentTarget) closeBlockModal();
});

let reportTarget = null;
document.getElementById('report-block-btn').addEventListener('click', async () => {
  if (!reportTarget) return;
  const target = reportTarget;
  reportTarget = null;
  document.getElementById('report-modal').style.display = 'none';
  if (target.tlKey) {
    await invoke('block_user', { timelineKey: target.tlKey, authorName: target.author || '' });
    purgeBlockedPostsFromCache(target.tlKey);
  } else if (target.manifestKey) {
    await invoke('hide_post', { manifestKey: target.manifestKey });
  }
});
document.getElementById('report-hide-btn').addEventListener('click', async () => {
  if (!reportTarget) return;
  const target = reportTarget;
  reportTarget = null;
  document.getElementById('report-modal').style.display = 'none';
  if (target.manifestKey) {
    await invoke('hide_post', { manifestKey: target.manifestKey });
  }
});
document.getElementById('report-contact-btn').addEventListener('click', () => {
  const mailUrl = 'mailto:moli_github@runbox.com?subject=Dewil%20Report';
  invoke('open_external_url', { url: mailUrl }).catch(err => showToast(err));
});
document.getElementById('report-close-btn').addEventListener('click', () => {
  reportTarget = null;
  document.getElementById('report-modal').style.display = 'none';
});
document.getElementById('report-modal').addEventListener('click', (e) => {
  if (e.target === e.currentTarget) {
    reportTarget = null;
    e.currentTarget.style.display = 'none';
  }
});

document.getElementById('timeline').addEventListener('click', async (e) => {
  const btn = e.target.closest('[data-like],[data-toggle-cmt],[data-toggle-untrusted],[data-toggle-meta],[data-fav],[data-repost],[data-send-cmt],[data-follow],[data-block],[data-report],[data-copy],[data-qr],[data-zoom]');
  if (!btn) return;
  if (btn.dataset.like) {
    try { await invoke('send_reaction', { manifestKey: btn.dataset.like, kind: 'like', text: null }); } catch (err) { showToast(err); }
  } else if (btn.dataset.toggleCmt) {
    const pid = btn.dataset.toggleCmt;
    if (openComments.has(pid)) openComments.delete(pid);
    else openComments.add(pid);
    updatePostComments(pid);
  } else if (btn.dataset.toggleUntrusted) {
    const pid = btn.dataset.toggleUntrusted;
    if (revealedUntrusted.has(pid)) revealedUntrusted.delete(pid);
    else revealedUntrusted.add(pid);
    updatePostComments(pid);
  } else if (btn.dataset.toggleMeta) {
    const pid = btn.dataset.toggleMeta;
    if (openMeta.has(pid)) openMeta.delete(pid);
    else openMeta.add(pid);
    const el = document.getElementById('meta-' + pid);
    if (el) el.classList.toggle('open', openMeta.has(pid));
  } else if (btn.dataset.fav) {
    await invoke('toggle_favorite', { key: btn.dataset.fav });
  } else if (btn.dataset.repost) {
    try { await invoke('toggle_repost', { key: btn.dataset.repost }); } catch (err) { showToast(err); }
  } else if (btn.dataset.sendCmt) {
    const pid = btn.dataset.postId;
    const input = document.getElementById('cmt-' + pid);
    const text = input?.value.trim();
    if (!text) return;
    try {
      await invoke('send_reaction', { manifestKey: btn.dataset.sendCmt, kind: 'comment', text });
      input.value = '';
    } catch (err) { showToast(err); }
  } else if (btn.dataset.follow) {
    try { await invoke('follow_user', { key: btn.dataset.follow }); } catch (err) { showToast(err); }
  } else if (btn.dataset.block) {
    blockTarget = { tlKey: btn.dataset.block, author: btn.dataset.author || '' };
    document.getElementById('block-modal').style.display = 'flex';
  } else if (btn.dataset.report) {
    reportTarget = { manifestKey: btn.dataset.report, tlKey: btn.dataset.tl || '', author: btn.dataset.author || '' };
    document.getElementById('report-modal').style.display = 'flex';
  } else if (btn.dataset.qr) {
    openQrModal(t('post_key'), btn.dataset.qr, t('qr_post_hint'), 'post');
  } else if (btn.dataset.zoom) {
    document.getElementById('lightbox-img').src = btn.dataset.zoom;
    document.getElementById('lightbox').style.display = 'flex';
  }
});

document.getElementById('lightbox').addEventListener('click', (e) => {
  e.currentTarget.style.display = 'none';
});

// --- QR Code Display & Scan ---
const WEB_EDITION_BASE_URL = 'https://moli-green.github.io/moli-sns/web/';
let currentQrKey = '';
let currentQrShareParam = 'follow';
function openQrModal(title, key, hint = '', shareParam = 'follow') {
  if (!key) return;
  currentQrKey = key;
  currentQrShareParam = shareParam;
  document.getElementById('qr-title').textContent = title;
  document.getElementById('qr-hint').textContent = hint;
  document.getElementById('qr-svg').innerHTML = renderQrSvg(key, 220);
  document.getElementById('qr-key-text').textContent = key;
  document.getElementById('qr-copy-btn').textContent = t('copy');
  document.getElementById('qr-copy-url-btn').textContent = t('copy_web_url');
  document.getElementById('qr-modal').style.display = 'flex';
}

document.getElementById('qr-tl-btn').addEventListener('click', () => {
  const key = currentStatus?.timeline_key?.trim() || '';
  openQrModal(t('my_timeline_key'), key, t('qr_timeline_hint'), 'follow');
});
document.getElementById('qr-copy-btn').addEventListener('click', (e) => {
  if (!currentQrKey) return;
  navigator.clipboard.writeText(currentQrKey);
  e.target.textContent = t('copied');
  setTimeout(() => { e.target.textContent = t('copy'); }, 1200);
});
document.getElementById('qr-copy-url-btn').addEventListener('click', (e) => {
  if (!currentQrKey) return;
  const shareUrl = `${WEB_EDITION_BASE_URL}?${currentQrShareParam}=${currentQrKey}`;
  navigator.clipboard.writeText(shareUrl);
  e.target.textContent = t('copied');
  setTimeout(() => { e.target.textContent = t('copy_web_url'); }, 1200);
});
document.getElementById('qr-close-btn').addEventListener('click', () => {
  document.getElementById('qr-modal').style.display = 'none';
});
document.getElementById('qr-modal').addEventListener('click', (e) => {
  if (e.target === e.currentTarget) e.currentTarget.style.display = 'none';
});

let qrScanStream = null;
let qrScanRaf = 0;
let qrScanMode = 'follow';
const qrCanvas = document.createElement('canvas');
const qrCtx = qrCanvas.getContext('2d', { willReadFrequently: true });

function extractVldKey(raw) {
  const m = String(raw || '').match(/VLD0:[A-Za-z0-9_:-]+/);
  return m ? m[0] : String(raw || '').trim();
}

function stopQrScan() {
  if (qrScanRaf) { cancelAnimationFrame(qrScanRaf); qrScanRaf = 0; }
  if (qrScanStream) {
    for (const tr of qrScanStream.getTracks()) tr.stop();
    qrScanStream = null;
  }
  const video = document.getElementById('qr-video');
  video.srcObject = null;
  document.getElementById('qr-scan-modal').style.display = 'none';
}

function handleQrDecoded(rawText) {
  const key = extractVldKey(rawText);
  if (!key) return;
  const mode = qrScanMode;
  stopQrScan();
  if (mode === 'follow') {
    document.getElementById('follow-key').value = key;
    document.getElementById('follow-btn').click();
  } else {
    document.getElementById('fetch-post-key').value = key;
    document.getElementById('fetch-post-btn').click();
  }
}

function scanVideoLoop() {
  const video = document.getElementById('qr-video');
  if (!qrScanStream) return;
  if (video.readyState >= 2 && video.videoWidth > 0 && video.videoHeight > 0) {
    qrCanvas.width = video.videoWidth;
    qrCanvas.height = video.videoHeight;
    qrCtx.drawImage(video, 0, 0, qrCanvas.width, qrCanvas.height);
    const imgData = qrCtx.getImageData(0, 0, qrCanvas.width, qrCanvas.height);
    const code = jsQR(imgData.data, imgData.width, imgData.height);
    if (code && code.data) {
      handleQrDecoded(code.data);
      return;
    }
  }
  qrScanRaf = requestAnimationFrame(scanVideoLoop);
}

async function openQrScanModal(mode) {
  qrScanMode = mode;
  document.getElementById('qr-scan-title').textContent = mode === 'follow' ? t('qr_scan_timeline') : t('qr_scan_post');
  const statusEl = document.getElementById('qr-scan-status');
  const video = document.getElementById('qr-video');
  video.style.display = 'block';
  statusEl.textContent = t('qr_camera_hint');
  document.getElementById('qr-scan-modal').style.display = 'flex';
  try {
    if (!navigator.mediaDevices?.getUserMedia) throw new Error('no camera');
    qrScanStream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: 'environment' } });
    video.srcObject = qrScanStream;
    await video.play();
    qrScanRaf = requestAnimationFrame(scanVideoLoop);
  } catch (_err) {
    video.style.display = 'none';
    statusEl.textContent = t('qr_camera_unavail');
  }
}

document.getElementById('scan-follow-btn').addEventListener('click', () => openQrScanModal('follow'));
document.getElementById('scan-post-btn').addEventListener('click', () => openQrScanModal('post'));
document.getElementById('qr-scan-close-btn').addEventListener('click', stopQrScan);
document.getElementById('qr-scan-modal').addEventListener('click', (e) => {
  if (e.target === e.currentTarget) stopQrScan();
});
document.getElementById('qr-file-input').addEventListener('change', async (e) => {
  const file = e.target.files?.[0];
  e.target.value = '';
  if (!file) return;
  const statusEl = document.getElementById('qr-scan-status');
  try {
    const bmp = await createImageBitmap(file);
    qrCanvas.width = bmp.width;
    qrCanvas.height = bmp.height;
    qrCtx.drawImage(bmp, 0, 0);
    const imgData = qrCtx.getImageData(0, 0, qrCanvas.width, qrCanvas.height);
    const code = jsQR(imgData.data, imgData.width, imgData.height);
    if (code && code.data) {
      handleQrDecoded(code.data);
    } else {
      statusEl.textContent = t('qr_not_found');
    }
  } catch (_err) {
    statusEl.textContent = t('qr_not_found');
  }
});

let lastResumeMs = 0;
function triggerAppResume() {
  const now = Date.now();
  if (now - lastResumeMs < 5000) return;
  lastResumeMs = now;
  invoke('on_app_resume').catch(() => {});
  runBackgroundRefresh();
}
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible') triggerAppResume();
});
window.addEventListener('focus', triggerAppResume);
setInterval(() => {
  if (document.visibilityState === 'visible') runBackgroundRefresh();
}, 90000);

applyI18n();
updateMobileLayout();
bootstrap();
