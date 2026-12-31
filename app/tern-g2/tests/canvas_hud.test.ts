import { inflateSync } from 'node:zlib';
import {
   ImageRawDataUpdateResult, OsEventTypeList as Event, StartUpPageCreateResult,
   evenHubEventFromJson, validateEvenHubPageContainer,
   type EvenAppBridge, type ImageRawDataUpdate, type RebuildPageContainer,
} from '@evenrealities/even_hub_sdk';
import { expect, test } from 'bun:test';
import {
   HUD_HEIGHT, HUD_WIDTH, PALETTE, TILE_HEIGHT, TILE_WIDTH,
   encodeGray4, encodeGrayscalePng, encodePng, fnv1a, packGray4, quantizeToGray4, renderHudFrame,
   type HudCanvas2D,
} from '../src/canvas_hud';
import { IMAGE_CAPTURE_ID, display, handleEvent, toImagePageContainers } from '../src/even';
import { applyCanvasMirror, Lens, type CanvasMirrorElements, type Device, type Page } from '../src/lens';
import type { Frame, Gesture, HudData, InputSource, Link } from '../src/protocol';
import { buildTerminalIconPng, TERMINAL_ICON_SIZE } from '../src/terminal_icon';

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
      usdtRub: '',
      ompCount: 2,
      agyCount: 3,
      waitingCount: 1,
      rtt: 'OK <50ms',
      online: true,
      sessions: [
         { id: 's1', harness: 'AGY', name: 'G2', title: 'G2', status: 'waiting', activity: '2 или 3 ряда?', state: 'ЖДЁТ', urgent: true, origin: 'owner' },
         { id: 's2', harness: 'OMP', name: 'astra', title: 'astra', status: 'working', activity: 'Сборка', state: 'РАБОТА', urgent: false, origin: 'owner' },
      ],
      chats: [
         { id: 'c1', name: 'Алекс', count: 3, age: '2м', preview: 'Выходишь через 5 мин?' },
      ],
      selectedChat: 0,
      delivery: { app: 'Ozon', text: 'Курьер через 4 мин' },
      ...overrides,
   };
}

function sampleHomeFrame(overrides: Partial<Frame> = {}): Frame {
   return {
      revision: 1,
      mode: 'dashboard',
      screen: 'home',
      title: 'Tern',
      lines: [],
      hud: sampleDashboardHud(),
      page: 1,
      pages: 1,
      ...overrides,
   };
}

function hexToRgba(hex: string): [number, number, number, number] {
   const n = Number.parseInt(hex.slice(1), 16);
   return [(n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff, 255];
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

test('encodeGrayscalePng, encodePng, and 24x24 terminal.png produce valid spec-compliant PNGs', async () => {
   const w = 8;
   const h = 4;
   const levels = new Uint8Array(w * h);
   for (let i = 0; i < levels.length; i++) levels[i] = i % 16;

   const png = encodeGrayscalePng(levels, w, h);
   expect(Array.from(png.subarray(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);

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
   expect(chunks[0]!.data[8]).toBe(8);
   expect(chunks[0]!.data[9]).toBe(0);

   const raw = new Uint8Array(inflateSync(chunks[1]!.data));
   expect(raw.length).toBe(h * (w + 1));
   for (let y = 0; y < h; y++) {
      expect(raw[y * (w + 1)]).toBe(0);
      for (let x = 0; x < w; x++) {
         expect(raw[y * (w + 1) + 1 + x]).toBe(levels[y * w + x]! * 17);
      }
   }

   // Embedded 24x24 terminal.png for Astra v3 Home ID 1
   const iconPng = buildTerminalIconPng(encodeGrayscalePng);
   expect(Array.from(iconPng.subarray(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);
   const iconView = new DataView(iconPng.buffer, iconPng.byteOffset, iconPng.byteLength);
   expect(iconView.getUint32(16, false)).toBe(TERMINAL_ICON_SIZE);
   expect(iconView.getUint32(20, false)).toBe(TERMINAL_ICON_SIZE);

   const fallbackPng = await encodePng(null, levels, w, h);
   expect(fallbackPng).toEqual(png);

   const fakeBlobBytes = new Uint8Array([137, 80, 78, 71, 1, 2, 3, 4]);
   const fakeCanvas = {
      getContext() {
         return {
            createImageData: (cw: number, ch: number) => ({
               data: new Uint8ClampedArray(cw * ch * 4),
               width: cw,
               height: ch,
               colorSpace: 'srgb' as const,
            }),
            putImageData() {},
         };
      },
      toBlob(cb: BlobCallback) {
         cb(new Blob([fakeBlobBytes], { type: 'image/png' }));
      },
   };
   const fastPng = await encodePng(fakeCanvas, levels, w, h);
   expect(fastPng).toEqual(fakeBlobBytes);
});

test('Phone Mirror (renderHudFrame) matches Astra v3 §5 Native Plugin 1:1 with real hints and zero fake selectedChat/2x Обн./USDT', () => {
   // 1. Astra v3 Home Action Center
   const home = createRecordingCtx();
   renderHudFrame(home.ctx, sampleHomeFrame());
   const homeTexts = home.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(homeTexts).toContain('Tern · ЖДЁТ');
   expect(homeTexts).toContain('Входящие');
   expect(homeTexts).toContain('AGY · G2');
   expect(homeTexts).toContain('2 или 3 ряда?');
   expect(homeTexts).toContain('AyuGram (5)');
   expect(homeTexts).toContain('Ozon');
   expect(homeTexts).toContain('Запросы Tern (1)');
   expect(homeTexts).toContain('Сессии');
   expect(homeTexts).toContain('Carly');
   expect(homeTexts).toContain('Свайп: выбор');
   // Forbidden noise & false hints MUST NOT appear on Phone Mirror
   expect(homeTexts.some(t => /2×\s*:\s*обн/i.test(t))).toBe(false);
   expect(homeTexts.some(t => /usdt/i.test(t))).toBe(false);
   expect(homeTexts.some(t => /синк|ok <50ms/i.test(t))).toBe(false);
   // Without explicit focusId, NO fake selectedChat=0 bright highlight box is drawn
   expect(home.ops.some(o => o.op === 'stroke' && o.lineWidth === 1.5 && o.stroke === PALETTE.G4)).toBe(false);
   // Terminal icon pixels drawn inside (16, 26, 24, 24)
   expect(home.ops.some(o => o.op === 'fillRect' && o.x >= 16 && o.x < 40 && o.y >= 26 && o.y < 50 && o.fill === PALETTE.G4)).toBe(true);

   // 2. Review screen: full-width 2px bright frame and safe hint (NEVER 2×: Отпр!)
   const review = createRecordingCtx();
   renderHudFrame(review.ctx, {
      revision: 2,
      mode: 'telegram',
      screen: 'review',
      review: true,
      title: 'Проверка · Алекс',
      lines: ['Буду через 5 минут'],
      page: 1,
      pages: 1,
   });
   const reviewTexts = review.ops.filter(o => o.op === 'fillText').map(o => o.text);
   expect(reviewTexts).toContain('Проверка · Алекс');
   expect(reviewTexts).toContain('Буду через 5 минут');
   expect(reviewTexts).toContain('Удерж.: «Устраивает» · 2×: Черновик');
   expect(reviewTexts.some(t => /2×.*отпр/i.test(t))).toBe(false);
   expect(review.ops.some(o => o.op === 'stroke' && o.lineWidth === 2 && o.stroke === PALETTE.G4)).toBe(true);

   // 3. Idle clears canvas cleanly to pure black
   const idle = createRecordingCtx();
   renderHudFrame(idle.ctx, null);
   expect(idle.ops).toEqual([{ op: 'fillRect', x: 0, y: 0, w: HUD_WIDTH, h: HUD_HEIGHT, fill: PALETTE.G0 }]);
});

test('applyCanvasMirror drives the 576x288 canvas mirror and toggles home/review/idle states', () => {
   const rec = createRecordingCtx();
   const els: CanvasMirrorElements = {
      screen: { dataset: {} },
      canvas: { hidden: true, getContext: () => rec.ctx },
      empty: { hidden: false },
   };

   const frame = sampleHomeFrame();
   const state = applyCanvasMirror(els, frame);
   expect(state.active).toBe(true);
   expect(els.screen.dataset.screen).toBe('home');
   expect(els.screen.dataset.topology).toBe('home');
   expect(els.screen.dataset.review).toBe('false');
   expect(els.canvas.hidden).toBe(false);
   expect(els.empty.hidden).toBe(true);
   expect(rec.ops.some(o => o.op === 'fillText' && o.text === 'Tern · ЖДЁТ')).toBe(true);

   // Voice review sets data-review="true"
   applyCanvasMirror(els, {
      revision: 2,
      mode: 'telegram',
      screen: 'review',
      review: true,
      title: 'Проверка · Алекс',
      lines: ['Ок'],
      page: 1,
      pages: 1,
   });
   expect(els.screen.dataset.review).toBe('true');
   expect(els.screen.dataset.screen).toBe('review');

   // Idle / null blanks canvas and shows empty placeholder
   rec.ops.length = 0;
   applyCanvasMirror(els, null);
   expect(els.screen.dataset.mode).toBe('idle');
   expect(els.screen.dataset.screen).toBe('idle');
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
   expect(spec.textObject[0]!.containerID).toBe(IMAGE_CAPTURE_ID);
});

test('hybrid display() uploads 24x24 terminal.png asynchronously without blocking show(), cancels on pageGeneration change, and falls back to gray4', async () => {
   const rebuilds: RebuildPageContainer[] = [];
   const imageCalls: { id: number; name: string; len: number; isPng: boolean }[] = [];
   const iconDeferred = Promise.withResolvers<ImageRawDataUpdateResult>();

   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer(page: RebuildPageContainer) { rebuilds.push(page); return true; },
      async textContainerUpgrade() { return true; },
      async updateImageRawData(upd: ImageRawDataUpdate) {
         const json = upd.toJson();
         const data = json.imageData as number[];
         const isPng = data[0] === 137 && data[1] === 80 && data[2] === 78 && data[3] === 71;
         imageCalls.push({ id: json.containerID, name: json.containerName, len: data.length, isPng });
         if (imageCalls.length === 1) return iconDeferred.promise;
         return ImageRawDataUpdateResult.success;
      },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const page = display(bridge);
   expect(await page.start()).toBe(true);

   // show(homeFrame) resolves IMMEDIATELY while 24x24 terminal.png upload is still pending!
   const ok = await page.show(sampleHomeFrame());
   expect(ok).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(rebuilds[0]!.imageObject).toHaveLength(1);
   expect(rebuilds[0]!.imageObject![0]).toMatchObject({
      containerID: 1, containerName: 'terminal', xPosition: 16, yPosition: 26, width: 24, height: 24,
   });

   // Let microtask start async PNG upload
   await Promise.resolve();
   expect(imageCalls).toHaveLength(1);
   expect(imageCalls[0]).toMatchObject({ id: 1, name: 'terminal', isPng: true });

   // Wear-off clear preempts pending PNG upload and bumps pageGeneration so PNG format fallback is cancelled!
   expect(await page.show(null)).toBe(true);
   iconDeferred.resolve(ImageRawDataUpdateResult.imageToGray4Failed);
   for (let i = 0; i < 6; i++) await Promise.resolve();
   // No stale retry/fallback fired after blank clear!
   expect(imageCalls).toHaveLength(1);

   // Returning to Home probes PNG -> gray4 cleanly when not cancelled
   let calls2 = 0;
   (bridge as unknown as { updateImageRawData: (u: ImageRawDataUpdate) => Promise<ImageRawDataUpdateResult> }).updateImageRawData = async upd => {
      const data = upd.toJson().imageData as number[];
      const isPng = data[0] === 137 && data[1] === 80 && data[2] === 78 && data[3] === 71;
      imageCalls.push({ id: upd.containerID!, name: upd.containerName!, len: data.length, isPng });
      calls2++;
      return calls2 === 1 ? ImageRawDataUpdateResult.imageToGray4Failed : ImageRawDataUpdateResult.success;
   };
   expect(await page.show(sampleHomeFrame({ revision: 2 }))).toBe(true);
   for (let i = 0; i < 8; i++) await Promise.resolve();
   expect(imageCalls.slice(-2)).toEqual([
      { id: 1, name: 'terminal', len: imageCalls.at(-2)!.len, isPng: true },
      { id: 1, name: 'terminal', len: 288, isPng: false }, // 24*24/2 = 288 bytes gray4
   ]);
});

test('handleEvent routes scroll gestures from image-mode capture containerID 5', async () => {
   const worn: Device = { sn: 'g2', wear: 'worn', battery: 90, kind: 'glasses' };
   const gestures: [number, Gesture, InputSource, number | null][] = [];
   const frame = sampleHomeFrame();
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
