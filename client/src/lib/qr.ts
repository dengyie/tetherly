// Compact ISO/IEC 18004 Byte-mode QR Code generator (Versions 1–10 EC-M, dynamic EC-L fallback Versions 10–20).
// Zero external dependencies; outputs deterministic row-major boolean matrices and crisp SVG paths.

export type QrEcLevel = "M" | "L";

export type QrMatrix = {
  size: number;
  version: number;
  ecLevel: QrEcLevel;
  modules: boolean[];
};

type VersionSpec = {
  version: number;
  ecLevel: QrEcLevel;
  totalDataCw: number;
  ecPerBlock: number;
  g1Blocks: number;
  g1DataCw: number;
  g2Blocks: number;
  g2DataCw: number;
  alignment: readonly number[];
};

// ISO/IEC 18004 Table 9 — Versions 1..10, Error Correction Level M (up to 213 UTF-8 bytes).
const VERSION_SPECS_M: readonly VersionSpec[] = [
  { version: 1, ecLevel: "M", totalDataCw: 16, ecPerBlock: 10, g1Blocks: 1, g1DataCw: 16, g2Blocks: 0, g2DataCw: 0, alignment: [] },
  { version: 2, ecLevel: "M", totalDataCw: 28, ecPerBlock: 16, g1Blocks: 1, g1DataCw: 28, g2Blocks: 0, g2DataCw: 0, alignment: [6, 18] },
  { version: 3, ecLevel: "M", totalDataCw: 44, ecPerBlock: 26, g1Blocks: 1, g1DataCw: 44, g2Blocks: 0, g2DataCw: 0, alignment: [6, 22] },
  { version: 4, ecLevel: "M", totalDataCw: 64, ecPerBlock: 18, g1Blocks: 2, g1DataCw: 32, g2Blocks: 0, g2DataCw: 0, alignment: [6, 26] },
  { version: 5, ecLevel: "M", totalDataCw: 86, ecPerBlock: 24, g1Blocks: 2, g1DataCw: 43, g2Blocks: 0, g2DataCw: 0, alignment: [6, 30] },
  { version: 6, ecLevel: "M", totalDataCw: 108, ecPerBlock: 16, g1Blocks: 4, g1DataCw: 27, g2Blocks: 0, g2DataCw: 0, alignment: [6, 34] },
  { version: 7, ecLevel: "M", totalDataCw: 124, ecPerBlock: 18, g1Blocks: 4, g1DataCw: 31, g2Blocks: 0, g2DataCw: 0, alignment: [6, 22, 38] },
  { version: 8, ecLevel: "M", totalDataCw: 154, ecPerBlock: 22, g1Blocks: 2, g1DataCw: 38, g2Blocks: 2, g2DataCw: 39, alignment: [6, 24, 42] },
  { version: 9, ecLevel: "M", totalDataCw: 182, ecPerBlock: 22, g1Blocks: 3, g1DataCw: 36, g2Blocks: 2, g2DataCw: 37, alignment: [6, 26, 46] },
  { version: 10, ecLevel: "M", totalDataCw: 216, ecPerBlock: 26, g1Blocks: 4, g1DataCw: 43, g2Blocks: 1, g2DataCw: 44, alignment: [6, 28, 50] },
];

// ISO/IEC 18004 Table 9 — Versions 10..20, Error Correction Level L (fallback for >213 up to 858 UTF-8 bytes).
const VERSION_SPECS_L: readonly VersionSpec[] = [
  { version: 10, ecLevel: "L", totalDataCw: 274, ecPerBlock: 18, g1Blocks: 2, g1DataCw: 68, g2Blocks: 2, g2DataCw: 69, alignment: [6, 28, 50] },
  { version: 11, ecLevel: "L", totalDataCw: 324, ecPerBlock: 20, g1Blocks: 4, g1DataCw: 81, g2Blocks: 0, g2DataCw: 0, alignment: [6, 30, 54] },
  { version: 12, ecLevel: "L", totalDataCw: 370, ecPerBlock: 24, g1Blocks: 2, g1DataCw: 92, g2Blocks: 2, g2DataCw: 93, alignment: [6, 32, 58] },
  { version: 13, ecLevel: "L", totalDataCw: 428, ecPerBlock: 26, g1Blocks: 4, g1DataCw: 107, g2Blocks: 0, g2DataCw: 0, alignment: [6, 34, 62] },
  { version: 14, ecLevel: "L", totalDataCw: 461, ecPerBlock: 30, g1Blocks: 3, g1DataCw: 115, g2Blocks: 1, g2DataCw: 116, alignment: [6, 26, 46, 66] },
  { version: 15, ecLevel: "L", totalDataCw: 523, ecPerBlock: 22, g1Blocks: 5, g1DataCw: 87, g2Blocks: 1, g2DataCw: 88, alignment: [6, 26, 48, 70] },
  { version: 16, ecLevel: "L", totalDataCw: 589, ecPerBlock: 24, g1Blocks: 5, g1DataCw: 98, g2Blocks: 1, g2DataCw: 99, alignment: [6, 26, 50, 74] },
  { version: 17, ecLevel: "L", totalDataCw: 647, ecPerBlock: 28, g1Blocks: 1, g1DataCw: 107, g2Blocks: 5, g2DataCw: 108, alignment: [6, 30, 54, 78] },
  { version: 18, ecLevel: "L", totalDataCw: 721, ecPerBlock: 30, g1Blocks: 5, g1DataCw: 120, g2Blocks: 1, g2DataCw: 121, alignment: [6, 30, 56, 82] },
  { version: 19, ecLevel: "L", totalDataCw: 795, ecPerBlock: 28, g1Blocks: 3, g1DataCw: 113, g2Blocks: 4, g2DataCw: 114, alignment: [6, 30, 58, 86] },
  { version: 20, ecLevel: "L", totalDataCw: 861, ecPerBlock: 28, g1Blocks: 3, g1DataCw: 107, g2Blocks: 5, g2DataCw: 108, alignment: [6, 34, 62, 90] },
];

const VERSION_SPECS: readonly VersionSpec[] = [...VERSION_SPECS_M, ...VERSION_SPECS_L];

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);

{
  let x = 1;
  for (let i = 0; i < 255; i += 1) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i += 1) {
    GF_EXP[i] = GF_EXP[i - 255];
  }
}

function gfMul(a: number, b: number): number {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function rsGeneratorPoly(ecCount: number): Uint8Array {
  let poly = new Uint8Array([1]);
  for (let i = 0; i < ecCount; i += 1) {
    const next = new Uint8Array(poly.length + 1);
    const factor = GF_EXP[i];
    for (let j = 0; j < poly.length; j += 1) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], factor);
    }
    poly = next;
  }
  return poly;
}

function rsComputeEc(data: Uint8Array, ecCount: number): Uint8Array {
  const gen = rsGeneratorPoly(ecCount);
  const buf = new Uint8Array(data.length + ecCount);
  buf.set(data);
  for (let i = 0; i < data.length; i += 1) {
    const factor = buf[i];
    if (factor === 0) continue;
    for (let j = 0; j < gen.length; j += 1) {
      buf[i + j] ^= gfMul(gen[j], factor);
    }
  }
  return buf.slice(data.length);
}

function maxByteCapacity(spec: VersionSpec): number {
  const countBits = spec.version >= 10 ? 16 : 8;
  const availableBits = spec.totalDataCw * 8 - 4 - countBits;
  return Math.floor(availableBits / 8);
}

function selectVersion(byteLen: number): VersionSpec | null {
  for (const spec of VERSION_SPECS) {
    if (byteLen <= maxByteCapacity(spec)) {
      return spec;
    }
  }
  return null;
}

function encodeDataCodewords(bytes: Uint8Array, spec: VersionSpec): Uint8Array {
  const bits: number[] = [];
  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i -= 1) {
      bits.push((val >> i) & 1);
    }
  };

  // Byte mode indicator: 0100
  pushBits(0b0100, 4);
  const countBits = spec.version >= 10 ? 16 : 8;
  pushBits(bytes.length, countBits);

  for (let i = 0; i < bytes.length; i += 1) {
    pushBits(bytes[i], 8);
  }

  const totalBits = spec.totalDataCw * 8;
  const terminatorLen = Math.min(4, totalBits - bits.length);
  for (let i = 0; i < terminatorLen; i += 1) bits.push(0);
  while (bits.length % 8 !== 0) bits.push(0);

  const codewords = new Uint8Array(spec.totalDataCw);
  const byteCount = bits.length / 8;
  for (let i = 0; i < byteCount; i += 1) {
    let b = 0;
    for (let j = 0; j < 8; j += 1) {
      b = (b << 1) | bits[i * 8 + j];
    }
    codewords[i] = b;
  }

  let padIdx = 0;
  for (let i = byteCount; i < spec.totalDataCw; i += 1) {
    codewords[i] = padIdx % 2 === 0 ? 0xec : 0x11;
    padIdx += 1;
  }
  return codewords;
}

function interleaveCodewords(dataCw: Uint8Array, spec: VersionSpec): number[] {
  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  let offset = 0;

  for (let i = 0; i < spec.g1Blocks; i += 1) {
    const block = dataCw.subarray(offset, offset + spec.g1DataCw);
    dataBlocks.push(block);
    ecBlocks.push(rsComputeEc(block, spec.ecPerBlock));
    offset += spec.g1DataCw;
  }
  for (let i = 0; i < spec.g2Blocks; i += 1) {
    const block = dataCw.subarray(offset, offset + spec.g2DataCw);
    dataBlocks.push(block);
    ecBlocks.push(rsComputeEc(block, spec.ecPerBlock));
    offset += spec.g2DataCw;
  }

  const out: number[] = [];
  const maxDataLen = Math.max(spec.g1DataCw, spec.g2DataCw);
  for (let col = 0; col < maxDataLen; col += 1) {
    for (let b = 0; b < dataBlocks.length; b += 1) {
      if (col < dataBlocks[b].length) {
        out.push(dataBlocks[b][col]);
      }
    }
  }
  for (let col = 0; col < spec.ecPerBlock; col += 1) {
    for (let b = 0; b < ecBlocks.length; b += 1) {
      out.push(ecBlocks[b][col]);
    }
  }
  return out;
}

function computeFormatBits(maskPattern: number, ecLevel: QrEcLevel): number {
  // ISO/IEC 18004 Table 25: EC Level M = 00, EC Level L = 01
  const ecIndicator = ecLevel === "L" ? 0b01 : 0b00;
  const data = (ecIndicator << 3) | (maskPattern & 0b111);
  let rem = data << 10;
  const gen = 0x537;
  for (let bit = 14; bit >= 10; bit -= 1) {
    if ((rem >> bit) & 1) {
      rem ^= gen << (bit - 10);
    }
  }
  return ((data << 10) | rem) ^ 0x5412;
}

function computeVersionBits(version: number): number {
  let rem = version << 12;
  const gen = 0x1f25;
  for (let bit = 17; bit >= 12; bit -= 1) {
    if ((rem >> bit) & 1) {
      rem ^= gen << (bit - 12);
    }
  }
  return (version << 12) | rem;
}

function placeFinderAndSeparators(modules: boolean[], isFunc: boolean[], size: number, top: number, left: number): void {
  for (let dr = -1; dr <= 7; dr += 1) {
    for (let dc = -1; dc <= 7; dc += 1) {
      const r = top + dr;
      const c = left + dc;
      if (r < 0 || r >= size || c < 0 || c >= size) continue;
      const idx = r * size + c;
      isFunc[idx] = true;
      if (dr === -1 || dr === 7 || dc === -1 || dc === 7) {
        modules[idx] = false;
      } else if (dr === 0 || dr === 6 || dc === 0 || dc === 6) {
        modules[idx] = true;
      } else if (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4) {
        modules[idx] = true;
      } else {
        modules[idx] = false;
      }
    }
  }
}

function placeAlignmentPattern(modules: boolean[], isFunc: boolean[], size: number, cr: number, cc: number): void {
  for (let dr = -2; dr <= 2; dr += 1) {
    for (let dc = -2; dc <= 2; dc += 1) {
      const r = cr + dr;
      const c = cc + dc;
      const idx = r * size + c;
      isFunc[idx] = true;
      const dist = Math.max(Math.abs(dr), Math.abs(dc));
      modules[idx] = dist === 0 || dist === 2;
    }
  }
}

function reserveFormatAndDark(modules: boolean[], isFunc: boolean[], size: number, version: number): void {
  for (let i = 0; i <= 8; i += 1) {
    if (i !== 6) {
      isFunc[8 * size + i] = true;
      isFunc[i * size + 8] = true;
    }
  }
  for (let i = size - 8; i < size; i += 1) {
    isFunc[8 * size + i] = true;
  }
  for (let i = size - 7; i < size; i += 1) {
    isFunc[i * size + 8] = true;
  }
  // Dark module at (4 * version + 9, 8)
  const darkIdx = (4 * version + 9) * size + 8;
  isFunc[darkIdx] = true;
  modules[darkIdx] = true;
}

function writeFormatInfo(modules: boolean[], size: number, maskPattern: number, ecLevel: QrEcLevel): void {
  const bits = computeFormatBits(maskPattern, ecLevel);
  // Top-left format strip (bits 14 down to 0)
  const coordsA: Array<[number, number]> = [
    [8, 0],
    [8, 1],
    [8, 2],
    [8, 3],
    [8, 4],
    [8, 5],
    [8, 7],
    [8, 8],
    [7, 8],
    [5, 8],
    [4, 8],
    [3, 8],
    [2, 8],
    [1, 8],
    [0, 8],
  ];
  for (let i = 0; i < 15; i += 1) {
    const bit = ((bits >> (14 - i)) & 1) === 1;
    const [r, c] = coordsA[i];
    modules[r * size + c] = bit;
  }

  // Bottom-left (bits 14..8) and top-right (bits 7..0)
  for (let i = 0; i < 7; i += 1) {
    const bit = ((bits >> (14 - i)) & 1) === 1;
    modules[(size - 1 - i) * size + 8] = bit;
  }
  for (let i = 7; i < 15; i += 1) {
    const bit = ((bits >> (14 - i)) & 1) === 1;
    modules[8 * size + (size - 15 + i)] = bit;
  }
}

function writeVersionInfo(modules: boolean[], isFunc: boolean[], size: number, version: number): void {
  if (version < 7) return;
  const bits = computeVersionBits(version);
  for (let i = 0; i < 18; i += 1) {
    const bit = ((bits >> i) & 1) === 1;
    const a = Math.floor(i / 3);
    const b = i % 3;
    const blIdx = (size - 11 + b) * size + a;
    const trIdx = a * size + (size - 11 + b);
    isFunc[blIdx] = true;
    isFunc[trIdx] = true;
    modules[blIdx] = bit;
    modules[trIdx] = bit;
  }
}

function maskMatches(mask: number, r: number, c: number): boolean {
  switch (mask) {
    case 0:
      return (r + c) % 2 === 0;
    case 1:
      return r % 2 === 0;
    case 2:
      return c % 3 === 0;
    case 3:
      return (r + c) % 3 === 0;
    case 4:
      return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0;
    case 5:
      return ((r * c) % 2) + ((r * c) % 3) === 0;
    case 6:
      return (((r * c) % 2) + ((r * c) % 3)) % 2 === 0;
    case 7:
      return (((r + c) % 2) + ((r * c) % 3)) % 2 === 0;
    default:
      return false;
  }
}

function computePenaltyScore(modules: boolean[], size: number): number {
  let penalty = 0;

  // N1: 5+ consecutive same-color modules in row or col
  for (let r = 0; r < size; r += 1) {
    let runColor = modules[r * size];
    let runLen = 1;
    for (let c = 1; c < size; c += 1) {
      const cur = modules[r * size + c];
      if (cur === runColor) {
        runLen += 1;
      } else {
        if (runLen >= 5) penalty += 3 + (runLen - 5);
        runColor = cur;
        runLen = 1;
      }
    }
    if (runLen >= 5) penalty += 3 + (runLen - 5);
  }
  for (let c = 0; c < size; c += 1) {
    let runColor = modules[c];
    let runLen = 1;
    for (let r = 1; r < size; r += 1) {
      const cur = modules[r * size + c];
      if (cur === runColor) {
        runLen += 1;
      } else {
        if (runLen >= 5) penalty += 3 + (runLen - 5);
        runColor = cur;
        runLen = 1;
      }
    }
    if (runLen >= 5) penalty += 3 + (runLen - 5);
  }

  // N2: 2x2 blocks of same color
  for (let r = 0; r < size - 1; r += 1) {
    for (let c = 0; c < size - 1; c += 1) {
      const v = modules[r * size + c];
      if (
        modules[r * size + c + 1] === v &&
        modules[(r + 1) * size + c] === v &&
        modules[(r + 1) * size + c + 1] === v
      ) {
        penalty += 3;
      }
    }
  }

  // N3: 1:1:3:1:1 finder-like pattern with 4 light modules on either side
  for (let r = 0; r < size; r += 1) {
    for (let c = 0; c <= size - 11; c += 1) {
      const base = r * size + c;
      const isA =
        !modules[base] &&
        !modules[base + 1] &&
        !modules[base + 2] &&
        !modules[base + 3] &&
        modules[base + 4] &&
        !modules[base + 5] &&
        modules[base + 6] &&
        modules[base + 7] &&
        modules[base + 8] &&
        !modules[base + 9] &&
        modules[base + 10];
      const isB =
        modules[base] &&
        !modules[base + 1] &&
        modules[base + 2] &&
        modules[base + 3] &&
        modules[base + 4] &&
        !modules[base + 5] &&
        modules[base + 6] &&
        !modules[base + 7] &&
        !modules[base + 8] &&
        !modules[base + 9] &&
        !modules[base + 10];
      if (isA || isB) penalty += 40;
    }
  }
  for (let c = 0; c < size; c += 1) {
    for (let r = 0; r <= size - 11; r += 1) {
      const isA =
        !modules[r * size + c] &&
        !modules[(r + 1) * size + c] &&
        !modules[(r + 2) * size + c] &&
        !modules[(r + 3) * size + c] &&
        modules[(r + 4) * size + c] &&
        !modules[(r + 5) * size + c] &&
        modules[(r + 6) * size + c] &&
        modules[(r + 7) * size + c] &&
        modules[(r + 8) * size + c] &&
        !modules[(r + 9) * size + c] &&
        modules[(r + 10) * size + c];
      const isB =
        modules[r * size + c] &&
        !modules[(r + 1) * size + c] &&
        modules[(r + 2) * size + c] &&
        modules[(r + 3) * size + c] &&
        modules[(r + 4) * size + c] &&
        !modules[(r + 5) * size + c] &&
        modules[(r + 6) * size + c] &&
        !modules[(r + 7) * size + c] &&
        !modules[(r + 8) * size + c] &&
        !modules[(r + 9) * size + c] &&
        !modules[(r + 10) * size + c];
      if (isA || isB) penalty += 40;
    }
  }

  // N4: dark module percentage deviation from 50%
  let darkCount = 0;
  for (let i = 0; i < modules.length; i += 1) {
    if (modules[i]) darkCount += 1;
  }
  const pct = (darkCount * 100) / modules.length;
  const k = Math.floor(Math.abs(pct - 50) / 5);
  penalty += k * 10;

  return penalty;
}

/**
 * Encode `text` as a UTF-8 Byte-mode QR Code matrix (Versions 1–10 EC-M, falling back dynamically
 * to EC-L across Versions 10–20 for payloads >213 bytes).
 * Returns `null` when `text` is empty or exceeds Version 20 EC-L capacity (858 UTF-8 bytes).
 */
export function encodeQrMatrix(text: string): QrMatrix | null {
  if (!text) return null;
  const utf8 = new TextEncoder().encode(text);
  const spec = selectVersion(utf8.length);
  if (!spec) return null;

  const size = spec.version * 4 + 17;
  const total = size * size;
  const base = new Array<boolean>(total).fill(false);
  const isFunc = new Array<boolean>(total).fill(false);

  // 1. Finder patterns + 1px separators
  placeFinderAndSeparators(base, isFunc, size, 0, 0);
  placeFinderAndSeparators(base, isFunc, size, 0, size - 7);
  placeFinderAndSeparators(base, isFunc, size, size - 7, 0);

  // 2. Timing patterns at row 6 and col 6
  for (let i = 8; i < size - 8; i += 1) {
    const dark = i % 2 === 0;
    const hIdx = 6 * size + i;
    const vIdx = i * size + 6;
    isFunc[hIdx] = true;
    isFunc[vIdx] = true;
    base[hIdx] = dark;
    base[vIdx] = dark;
  }

  // 3. Alignment patterns (skip corners overlapping finder patterns)
  const centers = spec.alignment;
  for (let i = 0; i < centers.length; i += 1) {
    for (let j = 0; j < centers.length; j += 1) {
      if (
        (i === 0 && j === 0) ||
        (i === 0 && j === centers.length - 1) ||
        (i === centers.length - 1 && j === 0)
      ) {
        continue;
      }
      placeAlignmentPattern(base, isFunc, size, centers[i], centers[j]);
    }
  }

  // 4. Reserve format info + dark module, and write version info (v7+)
  reserveFormatAndDark(base, isFunc, size, spec.version);
  writeVersionInfo(base, isFunc, size, spec.version);

  // 5. Place data + EC codewords in zig-zag order
  const dataCw = encodeDataCodewords(utf8, spec);
  const allCw = interleaveCodewords(dataCw, spec);
  let bitIndex = 0;
  const totalPayloadBits = allCw.length * 8;
  let goingUp = true;

  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step += 1) {
      const r = goingUp ? size - 1 - step : step;
      for (let dx = 0; dx < 2; dx += 1) {
        const c = right - dx;
        const idx = r * size + c;
        if (isFunc[idx]) continue;
        let bit = false;
        if (bitIndex < totalPayloadBits) {
          const cw = allCw[bitIndex >> 3];
          bit = ((cw >> (7 - (bitIndex & 7))) & 1) === 1;
          bitIndex += 1;
        }
        base[idx] = bit;
      }
    }
    goingUp = !goingUp;
  }

  // 6. Evaluate all 8 mask patterns and select the minimum-penalty matrix
  let bestModules = base;
  let bestPenalty = Infinity;

  for (let mask = 0; mask < 8; mask += 1) {
    const candidate = base.slice();
    for (let r = 0; r < size; r += 1) {
      for (let c = 0; c < size; c += 1) {
        const idx = r * size + c;
        if (!isFunc[idx] && maskMatches(mask, r, c)) {
          candidate[idx] = !candidate[idx];
        }
      }
    }
    writeFormatInfo(candidate, size, mask, spec.ecLevel);
    const penalty = computePenaltyScore(candidate, size);
    if (penalty < bestPenalty) {
      bestPenalty = penalty;
      bestModules = candidate;
    }
  }

  return { size, version: spec.version, ecLevel: spec.ecLevel, modules: bestModules };
}

/**
 * Convert a QR matrix into a single combined SVG `<path>` string (`M x y h1v1h-1z` per dark module)
 * with a configurable quiet zone (default 4 modules).
 */
export function qrMatrixToSvgPath(
  matrix: QrMatrix,
  quietZone = 4,
): { viewBoxSize: number; path: string } {
  const qz = Math.max(0, Math.floor(quietZone));
  const viewBoxSize = matrix.size + qz * 2;
  const parts: string[] = [];
  for (let r = 0; r < matrix.size; r += 1) {
    const rowOff = r * matrix.size;
    for (let c = 0; c < matrix.size; c += 1) {
      if (matrix.modules[rowOff + c]) {
        parts.push(`M${c + qz} ${r + qz}h1v1h-1z`);
      }
    }
  }
  return { viewBoxSize, path: parts.join("") };
}
