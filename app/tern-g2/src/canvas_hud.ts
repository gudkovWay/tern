import { layout, type ContainerSpec, type ListContainerSpec } from './lens';
import type { Frame } from './protocol';
import { getTerminalIconBitmap12 } from './terminal_icon';

export const HUD_WIDTH = 576;
export const HUD_HEIGHT = 288;
export const TILE_WIDTH = 288;
export const TILE_HEIGHT = 144;

export const PALETTE = {
   G0: '#000000',
   G_CARD: '#06150C',
   G1: '#174A2B',
   G2: '#288E50',
   G3: '#3DD475',
   G4: '#6BFF9E',
} as const;

export type TileSpec = {
   readonly id: number;
   readonly name: string;
   readonly x: number;
   readonly y: number;
   readonly w: number;
   readonly h: number;
   readonly zOrder: number;
};

export const TILE_GRID: readonly TileSpec[] = [
   { id: 1, name: 't0', x: 0, y: 0, w: TILE_WIDTH, h: TILE_HEIGHT, zOrder: 2 },
   { id: 2, name: 't1', x: TILE_WIDTH, y: 0, w: TILE_WIDTH, h: TILE_HEIGHT, zOrder: 3 },
   { id: 3, name: 't2', x: 0, y: TILE_HEIGHT, w: TILE_WIDTH, h: TILE_HEIGHT, zOrder: 4 },
   { id: 4, name: 't3', x: TILE_WIDTH, y: TILE_HEIGHT, w: TILE_WIDTH, h: TILE_HEIGHT, zOrder: 5 },
];

export type HudCanvas2D = Pick<
   CanvasRenderingContext2D,
   | 'fillStyle'
   | 'strokeStyle'
   | 'lineWidth'
   | 'font'
   | 'textAlign'
   | 'textBaseline'
   | 'fillRect'
   | 'beginPath'
   | 'moveTo'
   | 'lineTo'
   | 'quadraticCurveTo'
   | 'arc'
   | 'closePath'
   | 'fill'
   | 'stroke'
   | 'fillText'
   | 'measureText'
   | 'save'
   | 'restore'
>;

export type EncodedTile = {
   readonly id: number;
   readonly name: string;
   readonly hash: number;
   encodeGray4(): Uint8Array;
   encodePng(): Promise<Uint8Array>;
};

export type HudTileRenderer = {
   render(frame: Frame): EncodedTile[];
};

const SANS = '"Roboto", "Inter", "Noto Sans", system-ui, -apple-system, sans-serif';

function fontSpec(size: number, weight: 500 | 600 | 700 = 600): string {
   return `${weight} ${size}px ${SANS}`;
}

function textColorToPalette(level: number): string {
   if (level >= 4) return PALETTE.G4;
   if (level === 3) return PALETTE.G3;
   if (level === 2) return PALETTE.G2;
   return PALETTE.G1;
}

function borderColorToPalette(level: number): string {
   if (level >= 11) return PALETTE.G4;
   if (level >= 7) return PALETTE.G3;
   if (level >= 3) return PALETTE.G2;
   return PALETTE.G1;
}

function roundRectPath(ctx: HudCanvas2D, x: number, y: number, w: number, h: number, r: number) {
   const radius = Math.max(0, Math.min(r, w / 2, h / 2));
   ctx.beginPath();
   ctx.moveTo(x + radius, y);
   ctx.lineTo(x + w - radius, y);
   ctx.quadraticCurveTo(x + w, y, x + w, y + radius);
   ctx.lineTo(x + w, y + h - radius);
   ctx.quadraticCurveTo(x + w, y + h, x + w - radius, y + h);
   ctx.lineTo(x + radius, y + h);
   ctx.quadraticCurveTo(x, y + h, x, y + h - radius);
   ctx.lineTo(x, y + radius);
   ctx.quadraticCurveTo(x, y, x + radius, y);
   ctx.closePath();
}

function drawCard(
   ctx: HudCanvas2D,
   x: number,
   y: number,
   w: number,
   h: number,
   r: number,
   strokeColor: string,
   fillColor: string = PALETTE.G0,
   lineWidth = 1,
) {
   const inset = lineWidth === 1 ? 0.5 : lineWidth / 2;
   roundRectPath(ctx, x + inset, y + inset, w - inset * 2, h - inset * 2, r);
   ctx.fillStyle = fillColor;
   ctx.fill();
   ctx.strokeStyle = strokeColor;
   ctx.lineWidth = lineWidth;
   ctx.stroke();
}

function drawTerminalIcon(ctx: HudCanvas2D, x: number, y: number) {
   const rows = getTerminalIconBitmap12();
   ctx.fillStyle = PALETTE.G4;
   for (let ry = 0; ry < rows.length; ry++) {
      const row = rows[ry]!;
      for (let rx = 0; rx < row.length; rx++) {
         if (row[rx] === '#') {
            ctx.fillRect(x + rx * 2, y + ry * 2, 2, 2);
         }
      }
   }
}

function drawTextContainer(ctx: HudCanvas2D, c: ContainerSpec) {
   if (c.borderWidth > 0) {
      drawCard(
         ctx,
         c.x,
         c.y,
         c.w,
         c.h,
         c.borderRadius,
         borderColorToPalette(c.borderColor),
         c.borderWidth >= 2 ? PALETTE.G_CARD : PALETTE.G0,
         c.borderWidth,
      );
   }
   const pad = c.paddingLength > 0 ? c.paddingLength + c.borderWidth : 0;
   const lines = c.content.split('\n').filter(Boolean);
   if (lines.length === 0) return;

   const isHeader = c.name === 'brand' || c.name === 'hdr' || c.name === 'inbox_hdr';
   const isHint = c.name === 'hint' || c.name === 'foot';
   const fontSize = isHeader ? 18 : isHint ? 14 : 16;
   const lineHeight = isHeader
      ? 24
      : isHint
         ? 20
         : (c.name === 'body' && pad > 0 && lines.length >= 4 ? 22 : 24);
   ctx.font = fontSpec(fontSize, isHeader ? 700 : 600);
   ctx.fillStyle = textColorToPalette(c.textColor);
   ctx.textAlign = 'left';
   ctx.textBaseline = 'top';

   lines.forEach((line, idx) => {
      const drawY = c.y + pad + idx * lineHeight;
      if (drawY + fontSize <= c.y + c.h + 4) {
         ctx.fillText(line, c.x + pad, drawY);
      }
   });
}

function drawListContainer(ctx: HudCanvas2D, list: ListContainerSpec, focusId?: string) {
   const visible = list.items.slice(0, 5);
   if (visible.length === 0) return;

   const rowH = Math.min(34, Math.floor(list.h / Math.max(1, visible.length)));
   const compact = rowH <= 26;
   const gap = compact ? 2 : 4;
   const boxH = Math.max(12, rowH - gap);
   const fontSize = rowH <= 20 ? 12 : compact ? 13 : 15;
   const textOffsetY = compact ? Math.max(2, Math.floor((boxH - fontSize) / 2)) : 6;
   // Reflect real focusId if provided; never fabricate a fake selectedChat=0 highlight when focus is unknown!
   const focusedIdx = focusId
      ? visible.findIndex(item => item.id === focusId || item.targetId === focusId)
      : -1;

   visible.forEach((item, idx) => {
      const rowY = list.y + idx * rowH;
      const isFocused = focusedIdx === idx;
      if (list.selectBorder && isFocused) {
         drawCard(ctx, list.x, rowY, list.w, boxH, compact ? 4 : 6, PALETTE.G4, PALETTE.G_CARD, 1.5);
      } else {
         drawCard(ctx, list.x, rowY, list.w, boxH, compact ? 4 : 6, PALETTE.G1, PALETTE.G0, 1);
      }
      ctx.font = fontSpec(fontSize, isFocused ? 700 : 600);
      ctx.fillStyle = isFocused ? PALETTE.G4 : PALETTE.G3;
      ctx.textAlign = 'left';
      ctx.textBaseline = 'top';
      ctx.fillText(item.label, list.x + 10, rowY + textOffsetY);
   });
}

/**
 * Renders the EXACT Astra v3 §5 Native Plugin composition onto the 576x288 Phone Mirror canvas
 * so Phone Mirror and physical lenses have 1:1 visual & hint parity.
 */
export function renderHudFrame(ctx: HudCanvas2D, frame: Frame | null): void {
   ctx.save();
   ctx.fillStyle = PALETTE.G0;
   ctx.fillRect(0, 0, HUD_WIDTH, HUD_HEIGHT);

   const spec = layout(frame);
   if (!frame || spec.topology === 'blank') {
      ctx.restore();
      return;
   }

   for (const img of spec.images) {
      if (img.asset === 'terminal') {
         drawTerminalIcon(ctx, img.x, img.y);
      }
   }
   for (const c of spec.containers) {
      drawTextContainer(ctx, c);
   }
   for (const list of spec.lists) {
      drawListContainer(ctx, list, frame.focusId);
   }

   ctx.restore();
}

// Precomputed LUT mapping green/luminance intensity (0..255) to exact 4-bit micro-LED levels (0..15):
// #000000 (0) -> 0, #174A2B (74) -> 5, #288E50 (142) -> 9, #3DD475 (212) -> 12, #6BFF9E (255) -> 15.
const GRAY4_LUT = new Uint8Array(256);
(() => {
   const stops: readonly [number, number][] = [
      [0, 0],
      [74, 5],
      [142, 9],
      [212, 12],
      [255, 15],
   ];
   for (let s = 0; s < stops.length - 1; s++) {
      const [x0, y0] = stops[s]!;
      const [x1, y1] = stops[s + 1]!;
      for (let v = x0; v <= x1; v++) {
         const t = (v - x0) / (x1 - x0);
         GRAY4_LUT[v] = Math.max(0, Math.min(15, Math.round(y0 + t * (y1 - y0))));
      }
   }
})();

export function quantizeToGray4(rgba: Uint8ClampedArray | Uint8Array): Uint8Array {
   const pixels = Math.floor(rgba.length / 4);
   const levels = new Uint8Array(pixels);
   for (let i = 0, p = 0; p < pixels; i += 4, p++) {
      const r = rgba[i]!;
      const g = rgba[i + 1]!;
      const b = rgba[i + 2]!;
      const luma = Math.round(0.299 * r + 0.587 * g + 0.114 * b);
      const signal = g > luma ? g : luma;
      levels[p] = GRAY4_LUT[signal]!;
   }
   return levels;
}

export function packGray4(levels: Uint8Array): Uint8Array {
   const outLen = Math.ceil(levels.length / 2);
   const packed = new Uint8Array(outLen);
   for (let i = 0, p = 0; i < outLen; i++, p += 2) {
      const hi = (levels[p] ?? 0) & 0x0f;
      const lo = (levels[p + 1] ?? 0) & 0x0f;
      packed[i] = (hi << 4) | lo;
   }
   return packed;
}

export function encodeGray4(rgba: Uint8ClampedArray | Uint8Array, width: number, height: number): Uint8Array {
   const expected = width * height * 4;
   const slice = rgba.length === expected ? rgba : rgba.subarray(0, expected);
   return packGray4(quantizeToGray4(slice));
}

export function fnv1a(bytes: Uint8Array): number {
   let hash = 0x811c9dc5;
   for (let i = 0; i < bytes.length; i++) {
      hash ^= bytes[i]!;
      hash = Math.imul(hash, 0x01000193);
   }
   return hash >>> 0;
}

// Pure-TS IEEE CRC-32 table for spec-compliant PNG encoding.
const CRC_TABLE = new Uint32Array(256);
(() => {
   for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) {
         c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
      }
      CRC_TABLE[n] = c >>> 0;
   }
})();

function crc32(bytes: Uint8Array): number {
   let c = 0xffffffff;
   for (let i = 0; i < bytes.length; i++) {
      c = CRC_TABLE[(c ^ bytes[i]!) & 0xff]! ^ (c >>> 8);
   }
   return (c ^ 0xffffffff) >>> 0;
}

function adler32(bytes: Uint8Array): number {
   let a = 1;
   let b = 0;
   for (let i = 0; i < bytes.length; i++) {
      a = (a + bytes[i]!) % 65521;
      b = (b + a) % 65521;
   }
   return ((b << 16) | a) >>> 0;
}

function writeU32BE(buf: Uint8Array, offset: number, value: number) {
   buf[offset] = (value >>> 24) & 0xff;
   buf[offset + 1] = (value >>> 16) & 0xff;
   buf[offset + 2] = (value >>> 8) & 0xff;
   buf[offset + 3] = value & 0xff;
}

function pngChunk(type: string, data: Uint8Array): Uint8Array {
   const out = new Uint8Array(12 + data.length);
   writeU32BE(out, 0, data.length);
   out[4] = type.charCodeAt(0);
   out[5] = type.charCodeAt(1);
   out[6] = type.charCodeAt(2);
   out[7] = type.charCodeAt(3);
   out.set(data, 8);
   writeU32BE(out, 8 + data.length, crc32(out.subarray(4, 8 + data.length)));
   return out;
}

function zlibStore(raw: Uint8Array): Uint8Array {
   const maxBlock = 65535;
   const blocks = Math.max(1, Math.ceil(raw.length / maxBlock));
   const out = new Uint8Array(2 + raw.length + blocks * 5 + 4);
   out[0] = 0x78;
   out[1] = 0x01;
   let inPos = 0;
   let outPos = 2;
   for (let b = 0; b < blocks; b++) {
      const len = Math.min(maxBlock, raw.length - inPos);
      const isLast = b === blocks - 1 ? 1 : 0;
      out[outPos++] = isLast;
      out[outPos++] = len & 0xff;
      out[outPos++] = (len >>> 8) & 0xff;
      const nlen = (~len) & 0xffff;
      out[outPos++] = nlen & 0xff;
      out[outPos++] = (nlen >>> 8) & 0xff;
      out.set(raw.subarray(inPos, inPos + len), outPos);
      inPos += len;
      outPos += len;
   }
   writeU32BE(out, outPos, adler32(raw));
   return out;
}

// Spec-compliant 8-bit grayscale PNG encoder (color type 0) for crisp 4-bit micro-LED levels (0..15 -> 0..255).
export function encodeGrayscalePng(levels: Uint8Array, width: number, height: number): Uint8Array {
   const stride = width + 1;
   const scanlines = new Uint8Array(height * stride);
   for (let y = 0; y < height; y++) {
      const rowStart = y * stride;
      scanlines[rowStart] = 0; // filter None
      const srcRow = y * width;
      for (let x = 0; x < width; x++) {
         scanlines[rowStart + 1 + x] = ((levels[srcRow + x] ?? 0) & 0x0f) * 17;
      }
   }

   const ihdr = new Uint8Array(13);
   writeU32BE(ihdr, 0, width);
   writeU32BE(ihdr, 4, height);
   ihdr[8] = 8; // bit depth
   ihdr[9] = 0; // grayscale
   ihdr[10] = 0;
   ihdr[11] = 0;
   ihdr[12] = 0;

   const sig = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
   const cIhdr = pngChunk('IHDR', ihdr);
   const cIdat = pngChunk('IDAT', zlibStore(scanlines));
   const cIend = pngChunk('IEND', new Uint8Array(0));

   const out = new Uint8Array(sig.length + cIhdr.length + cIdat.length + cIend.length);
   let pos = 0;
   out.set(sig, pos); pos += sig.length;
   out.set(cIhdr, pos); pos += cIhdr.length;
   out.set(cIdat, pos); pos += cIdat.length;
   out.set(cIend, pos);
   return out;
}

type BlobCanvasContext = {
   createImageData(sw: number, sh: number): ImageData;
   putImageData(imageData: ImageData, dx: number, dy: number): void;
};

type BlobCanvas = {
   getContext(type: '2d'): BlobCanvasContext | null;
   toBlob(callback: BlobCallback, type?: string): void;
};

export async function encodePng(canvas: BlobCanvas | null, levels: Uint8Array, width: number, height: number): Promise<Uint8Array> {
   if (canvas && typeof canvas.toBlob === 'function') {
      const ctx = canvas.getContext('2d');
      if (ctx) {
         const img = ctx.createImageData(width, height);
         const data = img.data;
         for (let p = 0, i = 0; p < levels.length; p++, i += 4) {
            const v = ((levels[p] ?? 0) & 0x0f) * 17;
            data[i] = v;
            data[i + 1] = v;
            data[i + 2] = v;
            data[i + 3] = 255;
         }
         ctx.putImageData(img, 0, 0);
         const blob = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve, 'image/png'));
         if (blob) return new Uint8Array(await blob.arrayBuffer());
      }
   }
   return encodeGrayscalePng(levels, width, height);
}

export function createBrowserHudTileRenderer(): HudTileRenderer | null {
   return null;
}
