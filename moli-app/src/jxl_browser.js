import jxlEncFactory from '@jsquash/jxl/codec/enc/jxl_enc.js';
import jxlEncWasmUrl from '@jsquash/jxl/codec/enc/jxl_enc.wasm?url';
import { defaultOptions } from '@jsquash/jxl/meta.js';
import { initEmscriptenModule } from '@jsquash/jxl/utils.js';

const CHUNK_SIZE = 30720;
let encoderPromise = null;

function getEncoder() {
  if (!encoderPromise) {
    encoderPromise = initEmscriptenModule(jxlEncFactory, undefined, {
      locateFile: () => jxlEncWasmUrl,
    });
  }
  return encoderPromise;
}

async function encodeJxl(data, options = {}) {
  const mod = await getEncoder();
  const opts = { ...defaultOptions, ...options };
  const resultView = mod.encode(data.data, data.width, data.height, opts);
  if (!resultView) {
    throw new Error('JXL encoding failed');
  }
  return resultView.buffer;
}

async function fileToResizedImageData(file, maxEdge, squareCrop = false) {
  const bmp = await createImageBitmap(file);
  let sx = 0, sy = 0, sw = bmp.width, sh = bmp.height;
  let dw = bmp.width, dh = bmp.height;

  if (squareCrop) {
    const side = Math.min(sw, sh);
    sx = Math.floor((sw - side) / 2);
    sy = Math.floor((sh - side) / 2);
    sw = side;
    sh = side;
    dw = maxEdge;
    dh = maxEdge;
  } else {
    const longest = Math.max(sw, sh);
    if (longest > maxEdge) {
      const scale = maxEdge / longest;
      dw = Math.max(1, Math.round(sw * scale));
      dh = Math.max(1, Math.round(sh * scale));
    }
  }

  const canvas = document.createElement('canvas');
  canvas.width = dw;
  canvas.height = dh;
  const ctx = canvas.getContext('2d');
  ctx.drawImage(bmp, sx, sy, sw, sh, 0, 0, dw, dh);
  bmp.close();
  return {
    imageData: ctx.getImageData(0, 0, dw, dh),
    width: dw,
    height: dh,
  };
}

async function dualModeCompete(imageData, quality) {
  const bufVar = await encodeJxl(imageData, {
    effort: 7,
    quality,
    progressive: true,
    lossyModular: false,
  });
  const bufMod = await encodeJxl(imageData, {
    effort: 7,
    quality,
    progressive: true,
    lossyModular: true,
  });
  if (bufVar.byteLength <= bufMod.byteLength) {
    return { bytes: Array.from(new Uint8Array(bufVar)), mode: 'vardct' };
  }
  return { bytes: Array.from(new Uint8Array(bufMod)), mode: 'modular' };
}

export async function encodePostImages(file) {
  let thumbRes = await fileToResizedImageData(file, 512, false);
  let thumbOut = null;
  for (const q of [72, 60, 50, 40]) {
    const candidate = await dualModeCompete(thumbRes.imageData, q);
    if (candidate.bytes.length <= CHUNK_SIZE) {
      thumbOut = candidate;
      break;
    }
  }
  if (!thumbOut) {
    thumbRes = await fileToResizedImageData(file, 384, false);
    for (const q of [60, 45, 35]) {
      const candidate = await dualModeCompete(thumbRes.imageData, q);
      thumbOut = candidate;
      if (candidate.bytes.length <= CHUNK_SIZE) break;
    }
  }

  const mainRes = await fileToResizedImageData(file, 1600, false);
  let mainOut = await dualModeCompete(mainRes.imageData, 72);
  if (mainOut.bytes.length > 204800) {
    mainOut = await dualModeCompete(mainRes.imageData, 64);
  }

  return {
    thumb: { ...thumbOut, width: thumbRes.width, height: thumbRes.height },
    main: { ...mainOut, width: mainRes.width, height: mainRes.height },
  };
}

export async function encodeAvatarJxl(file) {
  const res = await fileToResizedImageData(file, 128, true);
  for (const q of [72, 55, 40]) {
    const out = await dualModeCompete(res.imageData, q);
    if (out.bytes.length <= 16384) return out.bytes;
  }
  const fallback = await dualModeCompete(res.imageData, 35);
  return fallback.bytes;
}
