import { inflateSync } from 'node:zlib';
import {
   ImageRawDataUpdateResult, OsEventTypeList as Event, StartUpPageCreateResult,
   evenHubEventFromJson, validateEvenHubPageContainer,
   type EvenAppBridge, type ImageRawDataUpdate, type RebuildPageContainer, type TextContainerUpgrade,
} from '@evenrealities/even_hub_sdk';
import { expect, test } from 'bun:test';
import {
   HUD_HEIGHT, HUD_WIDTH, PALETTE, TILE_GRID, TILE_HEIGHT, TILE_WIDTH,
   encodeGray4, encodeGrayscalePng, encodePng, fnv1a, packGray4, quantizeToGray4, renderHudFrame,
   type EncodedTile, type HudCanvas2D, type HudTileRenderer,
} from '../src/canvas_hud';
import { IMAGE_CAPTURE_ID, display, handleEvent, toImagePageContainers } from '../src/even';
import { applyCanvasMirror, Lens, type CanvasMirrorElements, type Device, type Page } from '../src/lens';
import type { Frame, Gesture, HudData, InputSource, Link } from '../src/protocol';

type DrawOp =
   | { op: 'fillRect'; x: number; y: number; w: number; h: number; fill: string }
   | { op: 'fillText'; text: string; x: number; y: number; fill: string; font: string; align: CanvasTextAlign }
   | { op: 'stroke'; stroke: string; lineWidth: number }
   | { op: 'fill'; fill: string }
   | { op: 'arc'; x: number; y: number; r: number };

function createRecordingCtx() {
   const ops: DrawOp[] = [];
   const ctx: HudCanvas2D = {
      fillStyle: '#000000',
      strokeStyle: '#000000',
      lineWidth: 1,
      font: '500 10px monospace',
      textAlign: 'left',
      textBaseline: 'top',
      save() {},
      restore() {},
      beginPath() {},
      moveTo() {},
      lineTo() {},
      quadraticCurveTo() {},
      closePath() {},
      arc(x, y, r) {
         ops.push({ op: 'arc', x, y, r });
      },
      fill() {
         ops.push({ op: 'fill', fill: String(ctx.fillStyle) });
      },
      stroke() {
         ops.push({ op: 'stroke', stroke: String(ctx.strokeStyle), lineWidth: ctx.lineWidth });
      },
      fillRect(x, y, w, h) {
         ops.push({ op: 'fillRect', x, y, w, h, fill: String(ctx.fillStyle) });
      },
      fillText(text, x, y) {
         ops.push({
            op: 'fillText',
            text,
            x,
            y,
            fill: String(ctx.fillStyle),
            font: ctx.font,
            align: ctx.textAlign,
         });
      },
      measureText(text) {
         const match = /(\d+)px/.exec(ctx.font);
         const px = match ? Number(match[1]) : 10;
         return { width: Array.from(text).length * px * 0.6 } as TextMetrics;
      },
   };
   return { ctx, ops };
}

function sampleDashboardHud(overrides: Partial<HudData> = {}): HudData {
   return {
      kind: 'dashboard',
      date: 'ЧТ 31 ДЕК',
      time: '20:27',
      battery: 85,
      unreadTotal: 5,
      weekPct: 64,
      limitsSub: 'CDX 37% · AGY 0%',
      usdtRub: '88.1₽',
      ompCount: 2,
      agyCount: 3,
      waitingCount: 1,
      rtt: 'OK <50ms',
      online: true,
      sessions: [
         { harness: 'AGY', name: 'tern-g2', state: 'ЖДЁТ', urgent: true },
         { harness: 'OMP', name: 'astra', state: 'RUN', urgent: false },
      ],
      chats: [
         { id: 'c1', name: 'Алекс', count: 3, age: '2м', preview: 'Выходишь через 5 мин? Могу кофе взять' },
         { id: 'c2', name: 'Дизайн-ревью', count: 1, age: '14м', preview: 'Скинул финальный макет дашборда' },
         { id: 'c3', name: 'Мама', count: 1, age: '1ч', preview: 'Позвони как освободишься' },
      ],
      selectedChat: 0,
      delivery: { app: 'OZON ДОСТАВКА', text: 'Курьер будет через 4 мин' },
      ...overrides,
   };
}

function sampleFrame(hud: HudData, overrides: Partial<Frame> = {}): Frame {
   return {
      revision: 1,
      mode: hud.kind === 'dashboard' ? 'dashboard' : 'telegram',
      title: 'TERN · HUD',
      lines: ['20:27 · 85%', 'WEEK 64% · 88.1₽'],
      rightLines: ['● AGY tern-g2 · ЖДЁТ', 'Алекс (3) · 2м'],
      footer: 'Hold: Уведомления · 2×: Обновить',
      page: 1,
      pages: 1,
      hud,
      ...overrides,
   };
}

function hexToRgba(hex: string): [number, number, number, number] {
   const n = Number.parseInt(hex.slice(1), 16);
   return [(n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff, 255];
}

function makeFakeTileRenderer(tileBytesFn: (frame: Frame) => Uint8Array[]): HudTileRenderer {
   return {
      render(frame: Frame): EncodedTile[] {
         const bufs = tileBytesFn(frame);
         return TILE_GRID.map((spec, idx) => {
            const levels = bufs[idx]!;
            const gray4 = packGray4(levels);
            const hash = fnv1a(gray4);
            return {
               id: spec.id,
               name: spec.name,
               hash,
               encodeGray4: () => gray4,
               encodePng: async () => encodeGrayscalePng(levels, spec.w, spec.h),
            };
         });
      },
   };
}

test('quantizeToGray4 maps exact 4-bit green micro-LED palette to levels 0, 5, 9, 12, 15 and packs nibbles', () => {
   const colors = [PALETTE.G0, PALETTE.G1, PALETTE.G2, PALETTE.G3, PALETTE.G4, PALETTE.G0];
   const rgba = new Uint8ClampedArray(colors.length * 4);
   colors.forEach((hex, idx) => {
      const [r, g, b, a] = hexToRgba(hex);
      rgba.set([r, g, b, a], idx * 4);
   });

   const levels = quantizeToGray4(rgba);
   expect(Array.from(levels)).toEqual([0, 5, 9, 12, 15, 0]);

   const packed = encodeGray4(rgba, 6, 1);
   expect(Array.from(packed)).toEqual([
      (0 << 4) | 5,
      (9 << 4) | 12,
      (15 << 4) | 0,
   ]);

   // Full tile size: 288 * 144 / 2 = 20736 bytes
   const fullTileRgba = new Uint8ClampedArray(TILE_WIDTH * TILE_HEIGHT * 4);
   const fullGray4 = encodeGray4(fullTileRgba, TILE_WIDTH, TILE_HEIGHT);
   expect(fullGray4.byteLength).toBe(20736);
});

test('fnv1a hashes deterministically and detects single-pixel tile diffs', () => {
   const a = new Uint8Array(20736);
   const b = new Uint8Array(20736);
   expect(fnv1a(a)).toBe(fnv1a(b));
   b[1024] = 0x05;
   expect(fnv1a(a)).not.toBe(fnv1a(b));
});

test('encodeGrayscalePng and encodePng produce valid spec-compliant PNGs with exact grayscale levels', async () => {
   const w = 8;
   const h = 4;
   const levels = new Uint8Array(w * h);
   for (let i = 0; i < levels.length; i++) levels[i] = i % 16;

   const png = encodeGrayscalePng(levels, w, h);
   // PNG signature
   expect(Array.from(png.subarray(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);

   // Parse chunks: IHDR, IDAT, IEND
   const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
   let pos = 8;
   const chunks: { type: string; data: Uint8Array }[] = [];
   while (pos < png.length) {
      const len = view.getUint32(pos, false);
      const type = String.fromCharCode(...png.subarray(pos + 4, pos + 8));
      const data = png.subarray(pos + 8, pos + 8 + len);
      chunks.push({ type, data });
      pos += 12 + len;
   }
   expect(chunks.map(c => c.type)).toEqual(['IHDR', 'IDAT', 'IEND']);

   const ihdr = new DataView(chunks[0]!.data.buffer, chunks[0]!.data.byteOffset, chunks[0]!.data.byteLength);
   expect(ihdr.getUint32(0, false)).toBe(w);
   expect(ihdr.getUint32(4, false)).toBe(h);
   expect(chunks[0]!.data[8]).toBe(8); // 8-bit
   expect(chunks[0]!.data[9]).toBe(0); // grayscale

   // Decompress IDAT via Node/Bun zlib and verify every pixel is level * 17
   const raw = new Uint8Array(inflateSync(chunks[1]!.data));
   expect(raw.length).toBe(h * (w + 1));
   for (let y = 0; y < h; y++) {
      expect(raw[y * (w + 1)]).toBe(0); // filter None
      for (let x = 0; x < w; x++) {
         expect(raw[y * (w + 1) + 1 + x]).toBe(levels[y * w + x]! * 17);
      }
   }

   // encodePng falls back cleanly when canvas is null
   const fallbackPng = await encodePng(null, levels, w, h);
   expect(fallbackPng).toEqual(png);

   // encodePng uses canvas.toBlob fast path when available
   const fakeBlobBytes = new Uint8Array([137, 80, 78, 71, 1, 2, 3, 4]);
   const fakeCanvas = {
      getContext() {
         return {
            createImageData: (cw: number, ch: number) => ({ data: new Uint8ClampedArray(cw * ch * 4) }),
            putImageData() {},
         } as unknown as CanvasRenderingContext2D;
      },
      toBlob(cb: BlobCallback) {
         cb(new Blob([fakeBlobBytes], { type: 'image/png' }));
      },
   };
   const fastPng = await encodePng(fakeCanvas, levels, w, h);
   expect(fastPng).toEqual(fakeBlobBytes);
});

test('renderHudFrame renders Variant A Dashboard (populated + empty states), Tree, Thread, Voice Dictate/Review, and Idle', () => {
   // 1. Populated Dashboard
   const dash = createRecordingCtx();
   renderHudFrame(dash.ctx, sampleFrame(sampleDashboardHud()));
   const dashTexts = dash.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(dashTexts).toContain('ЧТ 31 ДЕК');
   expect(dashTexts).toContain('85%');
   expect(dashTexts).toContain('20:27');
   expect(dashTexts).toContain('OK <50ms');
   expect(dashTexts).toContain('5');
   expect(dashTexts).toContain('CDX');
   expect(dashTexts).toContain('37%');
   expect(dashTexts).toContain('AGY');
   expect(dashTexts).toContain('0%');
   expect(dashTexts).not.toContain('USDT');
   expect(dashTexts).not.toContain('88.1₽');
   expect(dashTexts).toContain('OMP 2 · AGY 3');
   expect(dashTexts).toContain('TERN · СЕССИИ');
   expect(dashTexts).toContain('1 ЖДЁТ');
   expect(dashTexts).toContain('tern-g2');
   expect(dashTexts).toContain('AYUGRAM · 3 ЧАТА');
   expect(dashTexts).toContain('Алекс');
   expect(dashTexts).toContain('(3) 2м');
   expect(dashTexts).toContain('OZON ДОСТАВКА');
   // Vertical divider at x=220 and horizontal divider inside telemetry card at y=229
   expect(dash.ops).toContainEqual({ op: 'fillRect', x: 220, y: 8, w: 1, h: 274, fill: PALETTE.G1 });
   expect(dash.ops).toContainEqual({ op: 'fillRect', x: 16, y: 229, w: 188, h: 1, fill: PALETTE.G1 });
   // Every drawn text stays inside 576x288 bounds
   for (const op of dash.ops) {
      if (op.op === 'fillText') {
         expect(op.x).toBeGreaterThanOrEqual(0);
         expect(op.x).toBeLessThanOrEqual(HUD_WIDTH);
         expect(op.y).toBeGreaterThanOrEqual(0);
         expect(op.y).toBeLessThanOrEqual(HUD_HEIGHT);
      }
   }

   // 2. Empty Dashboard (no sessions, no chats, no delivery -> graceful empty cards, never blank void)
   const emptyDash = createRecordingCtx();
   renderHudFrame(emptyDash.ctx, sampleFrame(sampleDashboardHud({
      sessions: [],
      chats: [],
      delivery: null,
      waitingCount: 0,
      unreadTotal: 0,
      battery: null,
      weekPct: null,
   })));
   const emptyTexts = emptyDash.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(emptyTexts).toContain('IDLE · Нет активных задач');
   expect(emptyTexts).toContain('AyuGram · Новых нет');
   expect(emptyTexts).toContain('Hold: Уведомления · 2×: Обн.');

   // 3. Tree view
   const tree = createRecordingCtx();
   renderHudFrame(tree.ctx, sampleFrame(sampleDashboardHud({
      kind: 'tree',
      tree: {
         level: 'chats',
         apps: [
            { id: 'ayugram', label: 'AyuGram', sub: '3 чата', active: true },
            { id: 'ozon', label: 'Ozon Доставка', sub: '1 курьер', active: false },
         ],
         chats: [
            { id: 'c1', name: 'Алекс', count: 3, age: '2м', preview: 'Выходишь?', selected: true },
         ],
      },
   })));
   const treeTexts = tree.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(treeTexts).toContain('УВЕДОМЛЕНИЯ · ДЕРЕВО');
   expect(treeTexts).toContain('AyuGram');
   expect(treeTexts).toContain('Ozon Доставка');
   expect(treeTexts).toContain('(3) 2м');

   // 4. Thread view
   const thread = createRecordingCtx();
   renderHudFrame(thread.ctx, sampleFrame(sampleDashboardHud({
      kind: 'thread',
      thread: {
         app: 'AyuGram',
         chat: 'Алекс',
         count: 3,
         canReply: true,
         messages: [
            { sender: 'Алекс', time: '19:10', text: 'Привет!', latest: false },
            { sender: 'Алекс', time: '19:14', text: 'Выходишь через 5 мин?', latest: true },
         ],
      },
   })));
   const threadTexts = thread.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(threadTexts).toContain('AYUGRAM › АЛЕКС');
   expect(threadTexts).toContain('ПОСЛЕДНЕЕ');
   expect(threadTexts).toContain('УДЕРЖ.: ОТВЕТИТЬ ГОЛОСОМ В ЭТОТ ЧАТ');

   // 5. Voice dictate (with 36 vector waveform bars)
   const dictate = createRecordingCtx();
   renderHudFrame(dictate.ctx, sampleFrame(sampleDashboardHud({
      kind: 'voice_dictate',
      voice: { chat: 'Алекс', stage: 'dictating', elapsedSec: 12, text: 'Да, выхожу через пять минут' },
   })));
   const dictateTexts = dictate.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(dictateTexts).toContain('00:12');
   expect(dictateTexts.some(t => t.includes('выхожу'))).toBe(true);

   // 6. Voice review (2px bright-bordered review card + two side-by-side action cards)
   const review = createRecordingCtx();
   renderHudFrame(review.ctx, sampleFrame(sampleDashboardHud({
      kind: 'voice_review',
      voice: { chat: 'Алекс', stage: 'review', elapsedSec: 14, text: 'Да, выхожу через 5 минут, бери два капучино.' },
   })));
   const reviewTexts = review.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(reviewTexts).toContain('«УСТРАИВАЕТ» / 2×');
   expect(reviewTexts).toContain('«ЧЕРНОВИК» / 1×');
   expect(review.ops.some(o => o.op === 'stroke' && o.lineWidth === 2 && o.stroke === PALETTE.G4)).toBe(true);

   // 7. Null / idle clears canvas cleanly to pure black
   const idle = createRecordingCtx();
   renderHudFrame(idle.ctx, null);
   expect(idle.ops).toEqual([{ op: 'fillRect', x: 0, y: 0, w: HUD_WIDTH, h: HUD_HEIGHT, fill: PALETTE.G0 }]);
});

test('applyCanvasMirror drives the 576x288 canvas mirror and toggles idle/review states', () => {
   const rec = createRecordingCtx();
   const els: CanvasMirrorElements = {
      screen: { dataset: {} },
      canvas: { hidden: true, getContext: () => rec.ctx },
      empty: { hidden: false },
   };

   const frame = sampleFrame(sampleDashboardHud());
   const state = applyCanvasMirror(els, frame);
   expect(state.active).toBe(true);
   expect(els.screen.dataset.mode).toBe('dashboard');
   expect(els.screen.dataset.hud).toBe('dashboard');
   expect(els.screen.dataset.review).toBe('false');
   expect(els.canvas.hidden).toBe(false);
   expect(els.empty.hidden).toBe(true);
   expect(rec.ops.some(o => o.op === 'fillText' && o.text === '20:27')).toBe(true);

   // Voice review sets data-review="true"
   applyCanvasMirror(els, sampleFrame(sampleDashboardHud({
      kind: 'voice_review',
      voice: { chat: 'Алекс', stage: 'review', elapsedSec: 5, text: 'Ок' },
   })));
   expect(els.screen.dataset.review).toBe('true');
   expect(els.screen.dataset.hud).toBe('voice_review');

   // Idle / null blanks canvas and shows empty placeholder
   rec.ops.length = 0;
   applyCanvasMirror(els, null);
   expect(els.screen.dataset.mode).toBe('idle');
   expect(els.screen.dataset.hud).toBe('');
   expect(els.canvas.hidden).toBe(true);
   expect(els.empty.hidden).toBe(false);
   expect(rec.ops).toEqual([{ op: 'fillRect', x: 0, y: 0, w: HUD_WIDTH, h: HUD_HEIGHT, fill: PALETTE.G0 }]);
});

test('toImagePageContainers produces SDK-valid 4x 288x144 image tiles + 1 invisible capture text container', () => {
   const spec = toImagePageContainers();
   expect(spec.containerTotalNum).toBe(5);
   expect(spec.imageObject).toHaveLength(4);
   expect(spec.textObject).toHaveLength(1);
   expect(validateEvenHubPageContainer(spec)).toEqual({ valid: true });

   expect(spec.imageObject.map(t => [t.containerID, t.xPosition, t.yPosition, t.width, t.height, t.zOrderIndex])).toEqual([
      [1, 0, 0, 288, 144, 2],
      [2, 288, 0, 288, 144, 3],
      [3, 0, 144, 288, 144, 4],
      [4, 288, 144, 288, 144, 5],
   ]);
   expect(spec.textObject[0]).toMatchObject({
      containerID: IMAGE_CAPTURE_ID,
      containerName: 'capture',
      xPosition: 0,
      yPosition: 0,
      width: 576,
      height: 288,
      isEventCapture: 1,
      content: '',
      zOrderIndex: 1,
   });
});

test('display() sends only dirty tiles sequentially, locks PNG on first success, and resets hashes on blank', async () => {
   const rebuilds: RebuildPageContainer[] = [];
   const imageCalls: { id: number; bytes: number[]; seq: number }[] = [];
   let inFlight = 0;
   let maxConcurrent = 0;
   let seq = 0;

   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer(page: RebuildPageContainer) { rebuilds.push(page); return true; },
      async textContainerUpgrade() { return true; },
      async updateImageRawData(upd: ImageRawDataUpdate) {
         inFlight++;
         maxConcurrent = Math.max(maxConcurrent, inFlight);
         await Promise.resolve();
         const json = upd.toJson();
         imageCalls.push({ id: json.containerID, bytes: json.imageData, seq: ++seq });
         inFlight--;
         return ImageRawDataUpdateResult.success;
      },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const tileLen = TILE_WIDTH * TILE_HEIGHT;
   const renderer = makeFakeTileRenderer(frame => {
      const t0 = new Uint8Array(tileLen).fill(1);
      const t1 = new Uint8Array(tileLen).fill(frame.revision === 2 ? 9 : 2);
      const t2 = new Uint8Array(tileLen).fill(3);
      const t3 = new Uint8Array(tileLen).fill(4);
      return [t0, t1, t2, t3];
   });

   const page = display(bridge, renderer);
   expect(await page.start()).toBe(true);

   // First frame: start() already initialized image topology (zero extra rebuilds!),
   // sends all 4 PNG tiles sequentially
   const f1 = sampleFrame(sampleDashboardHud(), { revision: 1 });
   expect(await page.show(f1)).toBe(true);
   expect(rebuilds).toHaveLength(0);
   expect(imageCalls.map(c => c.id)).toEqual([1, 2, 3, 4]);
   expect(maxConcurrent).toBe(1);
   // Verify PNG signature on first tile
   expect(imageCalls[0]!.bytes.slice(0, 8)).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);

   // Second frame: ONLY tile 2 changed -> zero rebuilds, ONLY 1 updateImageRawData call!
   imageCalls.length = 0;
   const f2 = sampleFrame(sampleDashboardHud(), { revision: 2 });
   expect(await page.show(f2)).toBe(true);
   expect(rebuilds).toHaveLength(0);
   expect(imageCalls.map(c => c.id)).toEqual([2]);

   // Identical frame: 0 image updates
   imageCalls.length = 0;
   expect(await page.show(f2)).toBe(true);
   expect(imageCalls).toHaveLength(0);

   // Blank clear -> rebuilds blank text container; returning to image mode rebuilds image topology & re-sends all 4 tiles
   expect(await page.show(null)).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(await page.show(f2)).toBe(true);
   expect(rebuilds).toHaveLength(2);
   expect(rebuilds[1]!.imageObject).toHaveLength(4);
   expect(imageCalls.map(c => c.id)).toEqual([1, 2, 3, 4]);
});

test('display() auto-probes PNG -> gray4 when host returns imageToGray4Failed and locks gray4', async () => {
   const calls: { id: number; len: number; isPng: boolean }[] = [];
   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer() { return true; },
      async textContainerUpgrade() { return true; },
      async updateImageRawData(upd: ImageRawDataUpdate) {
         const data = upd.toJson().imageData as number[];
         const isPng = data[0] === 137 && data[1] === 80 && data[2] === 78 && data[3] === 71;
         calls.push({ id: upd.containerID!, len: data.length, isPng });
         return isPng ? ImageRawDataUpdateResult.imageToGray4Failed : ImageRawDataUpdateResult.success;
      },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const tileLen = TILE_WIDTH * TILE_HEIGHT;
   const renderer = makeFakeTileRenderer(() => [
      new Uint8Array(tileLen).fill(1),
      new Uint8Array(tileLen).fill(2),
      new Uint8Array(tileLen).fill(3),
      new Uint8Array(tileLen).fill(4),
   ]);

   const page = display(bridge, renderer);
   expect(await page.start()).toBe(true);
   expect(await page.show(sampleFrame(sampleDashboardHud()))).toBe(true);

   // Tile 1 probes PNG (fails) -> immediately tries gray4 (succeeds) -> tiles 2..4 use gray4 directly!
   expect(calls.map(c => [c.id, c.isPng, c.len])).toEqual([
      [1, true, calls[0]!.len],
      [1, false, 20736],
      [2, false, 20736],
      [3, false, 20736],
      [4, false, 20736],
   ]);
});

test('display() cleanly falls back to 4-container text mode if both PNG and gray4 fail', async () => {
   const rebuilds: RebuildPageContainer[] = [];
   const upgrades: TextContainerUpgrade[] = [];
   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer(page: RebuildPageContainer) { rebuilds.push(page); return true; },
      async textContainerUpgrade(up: TextContainerUpgrade) { upgrades.push(up); return true; },
      async updateImageRawData() { return ImageRawDataUpdateResult.imageSizeInvalid; },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const tileLen = TILE_WIDTH * TILE_HEIGHT;
   const renderer = makeFakeTileRenderer(() => [
      new Uint8Array(tileLen).fill(1),
      new Uint8Array(tileLen).fill(2),
      new Uint8Array(tileLen).fill(3),
      new Uint8Array(tileLen).fill(4),
   ]);

   const page = display(bridge, renderer);
   expect(await page.start()).toBe(true);
   expect(await page.show(sampleFrame(sampleDashboardHud()))).toBe(true);

   // start() created image startup container directly; fallback only needed 1 rebuild into 4-container dashboard text mode!
   expect(rebuilds).toHaveLength(1);
   expect(rebuilds[0]!.containerTotalNum).toBe(4);
   expect(rebuilds[0]!.textObject).toHaveLength(4);

   // Subsequent updates stay in text mode cleanly without retrying image mode
   expect(await page.show(sampleFrame(sampleDashboardHud(), { revision: 2, rightLines: ['UPDATED'] }))).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(upgrades).toHaveLength(1);
   expect(upgrades[0]!.containerID).toBe(3);
});

test('handleEvent routes scroll gestures from image-mode capture containerID 5', async () => {
   const worn: Device = { sn: 'g2', wear: 'worn', battery: 90, kind: 'glasses' };
   const gestures: [number, Gesture, InputSource, number | null][] = [];
   const frame = sampleFrame(sampleDashboardHud());
   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show() { return true; },
      exit() {},
   };
   const link: Link = {
      async frame() { return frame; },
      async gesture(rev, g, src, idx) { gestures.push([rev, g, src, idx]); },
   };
   const lens = new Lens(page, () => {}, () => {}, () => 1000);
   lens.connect(link);
   for (let i = 0; i < 12; i++) await Promise.resolve();
   lens.tick();
   for (let i = 0; i < 12; i++) await Promise.resolve();

   handleEvent(
      evenHubEventFromJson({ type: 'textEvent', jsonData: { containerID: IMAGE_CAPTURE_ID, containerName: 'capture', eventType: Event.SCROLL_TOP_EVENT } }),
      lens,
      active => lens.visible(active),
   );
   for (let i = 0; i < 12; i++) await Promise.resolve();
   handleEvent(
      evenHubEventFromJson({ type: 'textEvent', jsonData: { containerID: IMAGE_CAPTURE_ID, containerName: 'capture', eventType: Event.SCROLL_BOTTOM_EVENT } }),
      lens,
      active => lens.visible(active),
   );
   for (let i = 0; i < 12; i++) await Promise.resolve();

   expect(gestures).toEqual([
      [1, 'up', 'unknown', null],
      [1, 'down', 'unknown', null],
   ]);
});
