import init, * as wasm from '../pkg/moli_wasm.js';

const eventListeners = new Map();
let startPromise = null;

function showWebTransportWarningIfNeeded() {
  if (
    typeof window !== 'undefined' &&
    window.location.protocol === 'https:' &&
    typeof globalThis.WebTransport === 'undefined'
  ) {
    const el = document.getElementById('webtransport-warn');
    if (el) {
      const isJa = (navigator.language || '').toLowerCase().startsWith('ja');
      el.innerHTML = isJa
        ? '⚠️ このブラウザは <strong>WebTransport</strong> に未対応のため、HTTPS ページから Veilid ネットワークへ接続できません。<strong>Chrome / Edge / Firefox</strong> をご利用いただくか、<a href="../" style="color:inherit;text-decoration:underline;">ネイティブアプリ版（iOS / Android / Desktop）</a>をご利用ください。'
        : '⚠️ This browser does not support <strong>WebTransport</strong>, which is required to connect to Veilid from an HTTPS page. Please use <strong>Chrome / Edge / Firefox</strong> or install the <a href="../" style="color:inherit;text-decoration:underline;">native app (iOS / Android / Desktop)</a>.';
      el.style.display = 'block';
    }
  }
}

function dispatchEvent(eventName, payload) {
  const set = eventListeners.get(eventName);
  if (!set) return;
  for (const cb of set) {
    try {
      cb({ event: eventName, payload });
    } catch (e) {
      console.error('[wasm_bridge] listener error:', e);
    }
  }
}

async function ensureStarted() {
  if (!startPromise) {
    startPromise = (async () => {
      showWebTransportWarningIfNeeded();
      await init();
      await wasm.start_sns('Web User', (jsonStr) => {
        try {
          const payload = JSON.parse(jsonStr);
          dispatchEvent('moli-event', payload);
        } catch (e) {
          console.error('[wasm_bridge] failed to parse event:', e);
        }
      });
    })();
  }
  return startPromise;
}

export async function listen(eventName, handler) {
  if (!eventListeners.has(eventName)) {
    eventListeners.set(eventName, new Set());
  }
  eventListeners.get(eventName).add(handler);
  return () => {
    const set = eventListeners.get(eventName);
    if (set) set.delete(handler);
  };
}

export async function invoke(cmd, args = {}) {
  if (cmd === 'on_app_resume') return null;
  if (cmd === 'open_external_url') {
    const url = String(args.url || '');
    if (url.startsWith('mailto:') || url.startsWith('https://')) {
      window.location.href = url;
    }
    return null;
  }

  await ensureStarted();

  switch (cmd) {
    case 'get_status':
      return JSON.parse(wasm.get_status());
    case 'list_posts':
      return JSON.parse(wasm.list_posts());
    case 'list_favorites':
      return JSON.parse(wasm.list_favorites());
    case 'refresh_home':
      await wasm.refresh_home();
      return null;
    case 'publish_post':
      return JSON.parse(
        await wasm.publish_post(
          args.text || '',
          new Uint8Array(args.thumbJxl),
          args.thumbW,
          args.thumbH,
          args.thumbMode,
          new Uint8Array(args.mainJxl),
          args.mainW,
          args.mainH,
          args.mainMode,
          Boolean(args.storeInDht),
        ),
      );
    case 'update_profile':
      return JSON.parse(
        await wasm.update_profile(
          args.authorName || '',
          args.bio || '',
          args.avatarJxl ? new Uint8Array(args.avatarJxl) : undefined,
          Boolean(args.clearAvatar),
        ),
      );
    case 'follow_user':
      return JSON.parse(await wasm.follow_user(args.key || ''));
    case 'unfollow_user':
      return JSON.parse(wasm.unfollow_user(args.key || ''));
    case 'fetch_post_by_key':
      return JSON.parse(await wasm.fetch_post_by_key(args.key || ''));
    case 'send_reaction':
      return JSON.parse(
        await wasm.send_reaction(args.manifestKey || '', args.kind || '', args.text ?? undefined),
      );
    case 'toggle_favorite':
      return JSON.parse(wasm.toggle_favorite(args.key || ''));
    case 'toggle_repost':
      return JSON.parse(await wasm.toggle_repost(args.key || ''));
    case 'block_user':
      return JSON.parse(wasm.block_user(args.timelineKey || '', args.authorName || ''));
    case 'unblock_user':
      return JSON.parse(wasm.unblock_user(args.timelineKey || ''));
    case 'hide_post':
      return JSON.parse(wasm.hide_post(args.manifestKey || ''));
    case 'read_image_b64':
      return '';
    default:
      throw new Error(`Unsupported WASM command: ${cmd}`);
  }
}
