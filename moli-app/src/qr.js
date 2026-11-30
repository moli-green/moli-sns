// Lightweight self-contained QR Code SVG generator (Byte mode, ECC Level M, Versions 1-6, up to 106 UTF-8 bytes)

const VERSION_SPECS = [
  null,
  { size: 21, data: 16, blocks: 1, ecc: 10, align: [] },
  { size: 25, data: 28, blocks: 1, ecc: 16, align: [6, 18] },
  { size: 29, data: 44, blocks: 1, ecc: 26, align: [6, 22] },
  { size: 33, data: 64, blocks: 2, ecc: 18, align: [6, 26] },
  { size: 37, data: 86, blocks: 2, ecc: 24, align: [6, 30] },
  { size: 41, data: 108, blocks: 4, ecc: 16, align: [6, 34] },
];

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);
(() => {
  let x = 1;
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255];
})();

function gfMul(a, b) {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function rsGeneratorPoly(deg) {
  let poly = [1];
  for (let i = 0; i < deg; i++) {
    const next = new Array(poly.length + 1).fill(0);
    const factor = GF_EXP[i];
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], factor);
    }
    poly = next;
  }
  return poly;
}

function rsRemainder(data, eccLen) {
  const gen = rsGeneratorPoly(eccLen);
  const res = new Uint8Array(data.length + eccLen);
  res.set(data);
  for (let i = 0; i < data.length; i++) {
    const coef = res[i];
    if (coef !== 0) {
      for (let j = 1; j < gen.length; j++) {
        res[i + j] ^= gfMul(gen[j], coef);
      }
    }
  }
  return res.slice(data.length);
}

function encodeBits(bytes, spec) {
  const bits = [];
  const pushBits = (val, len) => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  };
  pushBits(0b0100, 4); // Byte mode
  pushBits(bytes.length, 8); // Char count (8 bits for V1-V9)
  for (const b of bytes) pushBits(b, 8);
  const maxBits = spec.data * 8;
  const term = Math.min(4, maxBits - bits.length);
  pushBits(0, term);
  while (bits.length % 8 !== 0) bits.push(0);
  const out = [];
  for (let i = 0; i < bits.length; i += 8) {
    let v = 0;
    for (let j = 0; j < 8; j++) v = (v << 1) | bits[i + j];
    out.push(v);
  }
  const pads = [0xec, 0x11];
  for (let i = 0; out.length < spec.data; i++) out.push(pads[i % 2]);
  return new Uint8Array(out);
}

function interleave(dataBytes, spec) {
  const blockLen = spec.data / spec.blocks;
  const dataBlocks = [];
  const eccBlocks = [];
  for (let b = 0; b < spec.blocks; b++) {
    const slice = dataBytes.slice(b * blockLen, (b + 1) * blockLen);
    dataBlocks.push(slice);
    eccBlocks.push(rsRemainder(slice, spec.ecc));
  }
  const result = [];
  for (let i = 0; i < blockLen; i++) {
    for (let b = 0; b < spec.blocks; b++) result.push(dataBlocks[b][i]);
  }
  for (let i = 0; i < spec.ecc; i++) {
    for (let b = 0; b < spec.blocks; b++) result.push(eccBlocks[b][i]);
  }
  return result;
}

function buildMatrix(spec) {
  const n = spec.size;
  const mat = Array.from({ length: n }, () => new Int8Array(n).fill(-1));
  const func = Array.from({ length: n }, () => new Uint8Array(n));

  const setFunc = (r, c, val) => {
    if (r >= 0 && r < n && c >= 0 && c < n) {
      mat[r][c] = val ? 1 : 0;
      func[r][c] = 1;
    }
  };

  const drawFinder = (r0, c0) => {
    for (let dr = -1; dr <= 7; dr++) {
      for (let dc = -1; dc <= 7; dc++) {
        const r = r0 + dr, c = c0 + dc;
        if (r < 0 || r >= n || c < 0 || c >= n) continue;
        const on =
          dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6 &&
          (dr === 0 || dr === 6 || dc === 0 || dc === 6 || (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4));
        setFunc(r, c, on ? 1 : 0);
      }
    }
  };

  drawFinder(0, 0);
  drawFinder(0, n - 7);
  drawFinder(n - 7, 0);

  for (let i = 8; i < n - 8; i++) {
    setFunc(6, i, i % 2 === 0 ? 1 : 0);
    setFunc(i, 6, i % 2 === 0 ? 1 : 0);
  }

  for (const r0 of spec.align) {
    for (const c0 of spec.align) {
      if (func[r0][c0]) continue;
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          const on = Math.abs(dr) === 2 || Math.abs(dc) === 2 || (dr === 0 && dc === 0);
          setFunc(r0 + dr, c0 + dc, on ? 1 : 0);
        }
      }
    }
  }

  // Reserve format info & dark module
  for (let i = 0; i < 9; i++) {
    if (i !== 6) {
      setFunc(8, i, 0);
      setFunc(i, 8, 0);
    }
  }
  for (let i = 0; i < 8; i++) {
    setFunc(8, n - 1 - i, 0);
    setFunc(n - 1 - i, 8, 0);
  }
  setFunc(n - 8, 8, 1);

  return { mat, func, setFunc };
}

function placeData(mat, func, codewords) {
  const n = mat.length;
  let bitIdx = 0;
  const totalBits = codewords.length * 8;
  let up = true;
  for (let col = n - 1; col >= 1; col -= 2) {
    if (col === 6) col = 5;
    for (let step = 0; step < n; step++) {
      const r = up ? n - 1 - step : step;
      for (let dc = 0; dc < 2; dc++) {
        const c = col - dc;
        if (func[r][c]) continue;
        let bit = 0;
        if (bitIdx < totalBits) {
          bit = (codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1;
          bitIdx++;
        }
        mat[r][c] = bit;
      }
    }
    up = !up;
  }
}

const MASKS = [
  (r, c) => (r + c) % 2 === 0,
  (r, _c) => r % 2 === 0,
  (_r, c) => c % 3 === 0,
  (r, c) => (r + c) % 3 === 0,
  (r, c) => (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0,
  (r, c) => ((r * c) % 2) + ((r * c) % 3) === 0,
  (r, c) => (((r * c) % 2) + ((r * c) % 3)) % 2 === 0,
  (r, c) => (((r + c) % 2) + ((r * c) % 3)) % 2 === 0,
];

function formatBits(maskIdx) {
  // ECC M = 00
  const data = (0b00 << 3) | maskIdx;
  let rem = data << 10;
  const poly = 0x537;
  for (let i = 4; i >= 0; i--) {
    if (rem & (1 << (i + 10))) rem ^= poly << i;
  }
  return ((data << 10) | rem) ^ 0x5412;
}

function applyMaskAndFormat(baseMat, func, maskIdx) {
  const n = baseMat.length;
  const mat = baseMat.map((row) => new Int8Array(row));
  const maskFn = MASKS[maskIdx];
  for (let r = 0; r < n; r++) {
    for (let c = 0; c < n; c++) {
      if (!func[r][c] && maskFn(r, c)) mat[r][c] ^= 1;
    }
  }
  const fmt = formatBits(maskIdx);
  for (let i = 0; i < 6; i++) {
    const b = (fmt >>> i) & 1;
    mat[8][n - 1 - i] = b;
    mat[i][8] = b;
  }
  mat[8][n - 7] = (fmt >>> 6) & 1;
  mat[7][8] = (fmt >>> 6) & 1;
  mat[8][n - 8] = (fmt >>> 7) & 1;
  mat[8][8] = (fmt >>> 7) & 1;
  mat[8][7] = (fmt >>> 8) & 1;
  mat[n - 7][8] = (fmt >>> 8) & 1;
  for (let i = 9; i < 15; i++) {
    const b = (fmt >>> i) & 1;
    mat[8][14 - i] = b;
    mat[n - 15 + i][8] = b;
  }
  return mat;
}

function penaltyScore(mat) {
  const n = mat.length;
  let score = 0;
  for (let r = 0; r < n; r++) {
    let run = 1;
    for (let c = 1; c < n; c++) {
      if (mat[r][c] === mat[r][c - 1]) {
        run++;
        if (run === 5) score += 3;
        else if (run > 5) score += 1;
      } else run = 1;
    }
  }
  for (let c = 0; c < n; c++) {
    let run = 1;
    for (let r = 1; r < n; r++) {
      if (mat[r][c] === mat[r - 1][c]) {
        run++;
        if (run === 5) score += 3;
        else if (run > 5) score += 1;
      } else run = 1;
    }
  }
  for (let r = 0; r < n - 1; r++) {
    for (let c = 0; c < n - 1; c++) {
      const v = mat[r][c];
      if (v === mat[r][c + 1] && v === mat[r + 1][c] && v === mat[r + 1][c + 1]) score += 3;
    }
  }
  return score;
}

export function encodeQrMatrix(text) {
  const bytes = new TextEncoder().encode(text);
  let spec = null;
  for (let v = 1; v < VERSION_SPECS.length; v++) {
    if (bytes.length <= VERSION_SPECS[v].data - 2) {
      spec = VERSION_SPECS[v];
      break;
    }
  }
  if (!spec) throw new Error('QR payload too long (max 106 bytes)');
  const dataBytes = encodeBits(bytes, spec);
  const codewords = interleave(dataBytes, spec);
  const { mat, func } = buildMatrix(spec);
  placeData(mat, func, codewords);

  let bestMat = null;
  let bestScore = Infinity;
  for (let m = 0; m < 8; m++) {
    const candidate = applyMaskAndFormat(mat, func, m);
    const s = penaltyScore(candidate);
    if (s < bestScore) {
      bestScore = s;
      bestMat = candidate;
    }
  }
  return bestMat;
}

export function renderQrSvg(text, sizePx = 220) {
  const mat = encodeQrMatrix(text);
  const n = mat.length;
  const margin = 4;
  const total = n + margin * 2;
  let d = '';
  for (let r = 0; r < n; r++) {
    for (let c = 0; c < n; c++) {
      if (mat[r][c]) {
        d += `M${c + margin},${r + margin}h1v1h-1z`;
      }
    }
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${total} ${total}" width="${sizePx}" height="${sizePx}" shape-rendering="crispEdges"><rect width="${total}" height="${total}" fill="#ffffff"/><path d="${d}" fill="#000000"/></svg>`;
}
