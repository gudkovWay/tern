import type { Frame, HudChat, HudData, HudThread, HudTree, HudVoice } from './protocol';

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
const MONO = '"JetBrains Mono", "Roboto Mono", "SFMono-Regular", Menlo, Consolas, ui-monospace, monospace';

function fontSpec(size: number, weight: 500 | 600 | 700 = 600): string {
   return `${weight} ${size}px ${SANS}`;
}

function monoSpec(size: number, weight: 600 | 700 = 700): string {
   return `${weight} ${size}px ${MONO}`;
}

function cleanText(text: string): string {
   return text.replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, ' ').trim();
}

function pluralChats(count: number): string {
   const mod100 = count % 100;
   const mod10 = count % 10;
   if (mod100 >= 11 && mod100 <= 14) return 'ЧАТОВ';
   if (mod10 === 1) return 'ЧАТ';
   if (mod10 >= 2 && mod10 <= 4) return 'ЧАТА';
   return 'ЧАТОВ';
}

function formatDuration(sec: number): string {
   const clamped = Math.max(0, Math.floor(sec));
   const mins = Math.floor(clamped / 60);
   const rem = clamped % 60;
   return `${String(mins).padStart(2, '0')}:${String(rem).padStart(2, '0')}`;
}

function truncateText(ctx: HudCanvas2D, raw: string, maxWidth: number): string {
   const text = cleanText(raw);
   if (maxWidth <= 0 || !text) return '';
   if (ctx.measureText(text).width <= maxWidth) return text;
   const chars = Array.from(text);
   let lo = 0;
   let hi = chars.length;
   while (lo < hi) {
      const mid = Math.ceil((lo + hi) / 2);
      if (ctx.measureText(chars.slice(0, mid).join('') + '…').width <= maxWidth) lo = mid;
      else hi = mid - 1;
   }
   if (lo === 0) return ctx.measureText('…').width <= maxWidth ? '…' : '';
   return chars.slice(0, lo).join('') + '…';
}

function wrapText(ctx: HudCanvas2D, raw: string, maxWidth: number, maxLines: number): string[] {
   const text = cleanText(raw);
   if (!text || maxLines <= 0 || maxWidth <= 0) return [];
   const words = text.split(/\s+/);
   const lines: string[] = [];
   let current = '';
   for (let i = 0; i < words.length; i++) {
      const word = words[i]!;
      const candidate = current ? `${current} ${word}` : word;
      if (ctx.measureText(candidate).width <= maxWidth) {
         current = candidate;
         continue;
      }
      if (lines.length + 1 >= maxLines) {
         const remainder = [current, ...words.slice(i)].filter(Boolean).join(' ');
         lines.push(truncateText(ctx, remainder, maxWidth));
         return lines;
      }
      if (current) {
         lines.push(current);
         current = ctx.measureText(word).width <= maxWidth ? word : truncateText(ctx, word, maxWidth);
      } else {
         lines.push(truncateText(ctx, word, maxWidth));
         current = '';
      }
   }
   if (current && lines.length < maxLines) lines.push(current);
   return lines;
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

function drawHLine(ctx: HudCanvas2D, x1: number, x2: number, y: number, color: string) {
   ctx.fillStyle = color;
   ctx.fillRect(x1, y, Math.max(0, x2 - x1), 1);
}

function drawVLine(ctx: HudCanvas2D, x: number, y1: number, y2: number, color: string) {
   ctx.fillStyle = color;
   ctx.fillRect(x, y1, 1, Math.max(0, y2 - y1));
}

function drawDot(ctx: HudCanvas2D, cx: number, cy: number, r: number, color: string) {
   ctx.beginPath();
   ctx.arc(cx, cy, r, 0, Math.PI * 2);
   ctx.fillStyle = color;
   ctx.fill();
}

function drawTriangle(ctx: HudCanvas2D, x: number, cy: number, size: number, color: string) {
   const half = size / 2;
   ctx.beginPath();
   ctx.moveTo(x, cy - half);
   ctx.lineTo(x + size * 0.85, cy);
   ctx.lineTo(x, cy + half);
   ctx.closePath();
   ctx.fillStyle = color;
   ctx.fill();
}

function drawBatteryIcon(ctx: HudCanvas2D, x: number, y: number, pct: number | null) {
   const outlineColor = pct !== null ? PALETTE.G3 : PALETTE.G1;
   drawCard(ctx, x, y, 22, 11, 2, outlineColor, PALETTE.G0, 1);
   // Terminal nub
   ctx.fillStyle = outlineColor;
   ctx.fillRect(x + 22, y + 3, 2, 5);
   if (pct !== null && pct > 0) {
      const clamped = Math.max(0, Math.min(100, pct));
      const fillW = Math.max(3, Math.round((18 * clamped) / 100));
      ctx.fillStyle = clamped <= 20 ? PALETTE.G3 : PALETTE.G4;
      ctx.fillRect(x + 2, y + 2, fillW, 7);
   }
}

function drawText(
   ctx: HudCanvas2D,
   text: string,
   x: number,
   y: number,
   color: string,
   font: string,
   align: CanvasTextAlign = 'left',
   maxWidth?: number,
) {
   ctx.font = font;
   ctx.fillStyle = color;
   ctx.textAlign = align;
   ctx.textBaseline = 'top';
   const rendered = maxWidth !== undefined ? truncateText(ctx, text, maxWidth) : cleanText(text);
   if (rendered) ctx.fillText(rendered, x, y);
}

function renderChatCard(
   ctx: HudCanvas2D,
   chat: HudChat,
   x: number,
   y: number,
   w: number,
   h: number,
   active: boolean,
) {
   drawCard(ctx, x, y, w, h, 6, active ? PALETTE.G4 : PALETTE.G2, active ? PALETTE.G_CARD : PALETTE.G0, active ? 1.5 : 1);

   const meta = `(${chat.count}) ${chat.age}`;
   ctx.font = fontSpec(14, 700);
   const metaW = ctx.measureText(meta).width;
   drawText(ctx, meta, x + w - 10, y + 8, active ? PALETTE.G4 : PALETTE.G3, fontSpec(14, 700), 'right');

   const textX = active ? x + 24 : x + 10;
   if (active) drawTriangle(ctx, x + 10, y + 16, 9, PALETTE.G4);
   const nameMaxW = Math.max(20, x + w - 10 - metaW - 8 - textX);
   drawText(ctx, chat.name, textX, y + 6, active ? PALETTE.G4 : PALETTE.G3, fontSpec(17, 700), 'left', nameMaxW);

   const previewMaxW = Math.max(20, x + w - 10 - textX);
   drawText(ctx, chat.preview, textX, y + 31, active ? PALETTE.G3 : PALETTE.G3, fontSpec(15, 600), 'left', previewMaxW);
}

function parseUsageBars(hud: HudData): readonly [
   { label: string; pct: number | null },
   { label: string; pct: number | null },
] {
   const sub = cleanText(hud.limitsSub);
   const map = new Map<string, number>();
   const re = /([A-Za-zА-Яа-я0-9]+)\s+(\d{1,3})\s*%/g;
   for (const match of sub.matchAll(re)) {
      const key = match[1]!.toUpperCase();
      const val = Math.max(0, Math.min(100, Number(match[2])));
      if (!map.has(key)) map.set(key, val);
   }
   const cdx = map.has('CDX') ? map.get('CDX')! : (map.has('OMP') ? map.get('OMP')! : null);
   const agy = map.has('AGY') ? map.get('AGY')! : null;
   return [
      { label: 'CDX', pct: cdx ?? (agy === null ? hud.weekPct : null) },
      { label: 'AGY', pct: agy },
   ];
}

function drawUsageBarRow(
   ctx: HudCanvas2D,
   label: string,
   pct: number | null,
   y: number,
) {
   drawText(ctx, label, 16, y + 2, PALETTE.G3, fontSpec(15, 700), 'left');
   const pctStr = pct !== null ? `${pct}%` : '—';
   drawText(ctx, pctStr, 204, y, PALETTE.G4, fontSpec(18, 700), 'right');

   const barY = y + 24;
   drawCard(ctx, 16, barY, 188, 12, 6, PALETTE.G2, PALETTE.G0, 1);
   if (pct !== null && pct > 0) {
      const clamped = Math.max(0, Math.min(100, pct));
      const fillW = Math.max(8, Math.round((184 * clamped) / 100));
      roundRectPath(ctx, 18, barY + 2, fillW, 8, 4);
      ctx.fillStyle = PALETTE.G4;
      ctx.fill();
   }
}

function renderDashboard(ctx: HudCanvas2D, hud: HudData) {
   // --- Left column (x: 0..216) ---
   // Top row: date + battery icon + pct
   drawText(ctx, hud.date, 8, 8, PALETTE.G3, fontSpec(14, 700), 'left', 112);
   const battLabel = hud.battery !== null ? `${hud.battery}%` : '—%';
   ctx.font = fontSpec(14, 700);
   const battW = ctx.measureText(battLabel).width;
   drawText(ctx, battLabel, 212, 8, hud.battery !== null ? PALETTE.G4 : PALETTE.G2, fontSpec(14, 700), 'right');
   drawBatteryIcon(ctx, Math.round(212 - battW - 29), 10, hud.battery);

   // Giant bold clock
   const timeStr = cleanText(hud.time) || '--:--';
   let clockSize = 54;
   ctx.font = monoSpec(clockSize, 700);
   if (ctx.measureText(timeStr).width > 204) {
      clockSize = 46;
      ctx.font = monoSpec(clockSize, 700);
   }
   drawText(ctx, timeStr, 8, 30, PALETTE.G4, monoSpec(clockSize, 700), 'left', 204);

   // Status row: RTT / offline + unread pill
   const unreadStr = String(hud.unreadTotal);
   ctx.font = fontSpec(14, 700);
   const pillW = Math.max(46, Math.ceil(ctx.measureText(unreadStr).width) + 26);
   const pillX = 212 - pillW;
   const hasUnread = hud.unreadTotal > 0;
   drawCard(ctx, pillX, 92, pillW, 24, 12, hasUnread ? PALETTE.G4 : PALETTE.G2, hasUnread ? PALETTE.G_CARD : PALETTE.G0, hasUnread ? 1.5 : 1);
   drawDot(ctx, pillX + 12, 104, 3.5, hasUnread ? PALETTE.G4 : PALETTE.G2);
   drawText(ctx, unreadStr, 212 - 9, 97, hasUnread ? PALETTE.G4 : PALETTE.G3, fontSpec(14, 700), 'right');

   const rttMaxW = Math.max(40, pillX - 14);
   drawText(ctx, hud.rtt, 8, 97, hud.online ? PALETTE.G3 : PALETTE.G2, fontSpec(14, 700), 'left', rttMaxW);

   // Bordered telemetry card: dual weekly usage bars (CDX + AGY) + OMP/AGY session counts
   drawCard(ctx, 8, 124, 204, 158, 6, PALETTE.G2, PALETTE.G0, 1);
   const [cdxBar, agyBar] = parseUsageBars(hud);
   drawUsageBarRow(ctx, cdxBar.label, cdxBar.pct, 133);
   drawUsageBarRow(ctx, agyBar.label, agyBar.pct, 179);

   // Hairline divider inside telemetry card
   drawHLine(ctx, 16, 204, 229, PALETTE.G1);

   // OMP / AGY counts row (centered, large & bold)
   const countsStr = `OMP ${hud.ompCount} · AGY ${hud.agyCount}`;
   drawText(ctx, countsStr, 110, 243, PALETTE.G4, fontSpec(19, 700), 'center', 188);

   // --- Vertical hairline divider ---
   drawVLine(ctx, 220, 8, 282, PALETTE.G1);

   // --- Right column (x: 228..568, w: 340) ---
   // Sessions header
   drawText(ctx, 'TERN · СЕССИИ', 228, 7, PALETTE.G4, fontSpec(15, 700), 'left', 235);
   const sessBadge = hud.waitingCount > 0 ? `${hud.waitingCount} ЖДЁТ` : 'LIVE';
   const sessBadgeColor = hud.waitingCount > 0 ? PALETTE.G4 : (hud.online ? PALETTE.G3 : PALETTE.G2);
   drawText(ctx, sessBadge, 568, 8, sessBadgeColor, fontSpec(14, 700), 'right');

   // Bordered sessions card (x: 228, y: 28, w: 340, h: 68, r: 6)
   drawCard(ctx, 228, 28, 340, 68, 6, hud.waitingCount > 0 ? PALETTE.G3 : PALETTE.G2, PALETTE.G0, 1);
   const sessions = hud.sessions.slice(0, 2);
   if (sessions.length === 0) {
      drawDot(ctx, 244, 62, 4, PALETTE.G2);
      drawText(ctx, 'IDLE · Нет активных задач', 256, 53, PALETTE.G3, fontSpec(16, 600), 'left', 302);
   } else {
      sessions.forEach((sess, idx) => {
         const rowY = sessions.length === 1 ? 52 : (idx === 0 ? 37 : 67);
         drawDot(ctx, 241, rowY + 9, 4, sess.urgent ? PALETTE.G4 : PALETTE.G3);
         const harness = cleanText(sess.harness) || 'AI';
         drawText(ctx, harness, 252, rowY + 1, sess.urgent ? PALETTE.G4 : PALETTE.G4, fontSpec(15, 700), 'left', 42);

         const state = cleanText(sess.state);
         ctx.font = fontSpec(14, 700);
         const stateW = ctx.measureText(state).width;
         drawText(ctx, state, 558, rowY + 2, sess.urgent ? PALETTE.G4 : PALETTE.G3, fontSpec(14, 700), 'right');

         const nameMaxW = Math.max(40, 558 - stateW - 10 - 298);
         drawText(ctx, sess.name, 298, rowY, sess.urgent ? PALETTE.G4 : PALETTE.G3, fontSpec(16, 600), 'left', nameMaxW);
      });
   }

   // AyuGram header
   const chatCountLabel = `AYUGRAM · ${hud.chats.length} ${pluralChats(hud.chats.length)}`;
   drawText(ctx, chatCountLabel, 228, 102, PALETTE.G4, fontSpec(15, 700), 'left', 260);
   drawText(ctx, 'СИНК', 568, 104, PALETTE.G3, fontSpec(13, 700), 'right');

   // 2 large readable chat cards (h=57 each) or clean empty state
   const chats = hud.chats.slice(0, 2);
   if (chats.length === 0) {
      drawCard(ctx, 228, 124, 340, 118, 6, PALETTE.G2, PALETTE.G0, 1);
      drawText(ctx, 'AyuGram · Новых нет', 398, 158, PALETTE.G3, fontSpec(17, 700), 'center', 316);
      drawText(ctx, 'Удерж.: дерево уведомлений', 398, 186, PALETTE.G2, fontSpec(14, 600), 'center', 316);
   } else {
      const selected = Math.min(hud.selectedChat, chats.length - 1);
      chats.forEach((chat, idx) => {
         const cardY = 124 + idx * 61;
         renderChatCard(ctx, chat, 228, cardY, 340, 57, idx === selected);
      });
   }

   // Bottom bordered delivery / gesture bar (x: 228, y: 248, w: 340, h: 34, r: 6)
   if (hud.delivery) {
      drawCard(ctx, 228, 248, 340, 34, 6, PALETTE.G4, PALETTE.G_CARD, 1.5);
      const appText = cleanText(hud.delivery.app);
      ctx.font = fontSpec(14, 700);
      const appW = Math.min(130, ctx.measureText(appText).width);
      drawText(ctx, appText, 238, 256, PALETTE.G4, fontSpec(14, 700), 'left', 130);
      const bodyX = 238 + appW + 10;
      const bodyMaxW = Math.max(40, 558 - bodyX);
      drawText(ctx, hud.delivery.text, bodyX, 256, PALETTE.G3, fontSpec(14, 600), 'left', bodyMaxW);
   } else {
      drawCard(ctx, 228, 248, 340, 34, 6, PALETTE.G2, PALETTE.G0, 1);
      drawText(ctx, 'Hold: Уведомления · 2×: Обн.', 238, 256, PALETTE.G3, fontSpec(14, 700), 'left', 320);
   }
}

function renderTree(ctx: HudCanvas2D, hud: HudData) {
   const tree: HudTree = hud.tree ?? { level: 'apps', apps: [], chats: [] };

   // Header + hairline
   drawText(ctx, 'УВЕДОМЛЕНИЯ · ДЕРЕВО', 10, 8, PALETTE.G4, fontSpec(16, 700), 'left', 410);
   drawText(ctx, 'LIVE SYNC ✓', 566, 10, PALETTE.G3, fontSpec(13, 700), 'right');
   drawHLine(ctx, 10, 566, 32, PALETTE.G1);

   // Vertical divider between apps (w:184) and chats (w:356)
   drawVLine(ctx, 202, 38, 258, PALETTE.G1);

   // Left column: Apps
   drawText(ctx, 'ПРИЛОЖЕНИЯ', 10, 38, PALETTE.G3, fontSpec(13, 700), 'left');
   const apps = tree.apps.slice(0, 3);
   if (apps.length === 0) {
      drawCard(ctx, 10, 58, 184, 198, 6, PALETTE.G2, PALETTE.G0, 1);
      drawText(ctx, 'Пусто', 102, 148, PALETTE.G3, fontSpec(15, 600), 'center', 164);
   } else {
      apps.forEach((app, idx) => {
         const cardY = 58 + idx * 67;
         const focusApps = tree.level === 'apps';
         drawCard(
            ctx,
            10,
            cardY,
            184,
            62,
            6,
            app.active ? PALETTE.G4 : PALETTE.G2,
            app.active ? PALETTE.G_CARD : PALETTE.G0,
            app.active && focusApps ? 1.5 : 1,
         );
         const labelX = app.active ? 34 : 20;
         if (app.active) drawTriangle(ctx, 20, cardY + 20, 9, PALETTE.G4);
         drawText(ctx, app.label, labelX, cardY + 10, app.active ? PALETTE.G4 : PALETTE.G3, fontSpec(16, 700), 'left', 186 - labelX);
         drawText(ctx, app.sub, labelX, cardY + 35, app.active ? PALETTE.G3 : PALETTE.G3, fontSpec(13, 600), 'left', 186 - labelX);
      });
   }

   // Right column: Chats for active app
   const activeApp = apps.find(a => a.active) ?? apps[0];
   const rightHeader = activeApp ? `${cleanText(activeApp.label).toUpperCase()} › ЧАТЫ` : 'ЧАТЫ';
   drawText(ctx, rightHeader, 210, 38, PALETTE.G4, fontSpec(13, 700), 'left', 356);

   const chats = tree.chats.slice(0, 3);
   if (chats.length === 0) {
      drawCard(ctx, 210, 58, 356, 198, 6, PALETTE.G2, PALETTE.G0, 1);
      drawText(ctx, 'Нет активных чатов', 388, 148, PALETTE.G3, fontSpec(16, 600), 'center', 330);
   } else {
      const focusChats = tree.level === 'chats';
      chats.forEach((chat, idx) => {
         const cardY = 58 + idx * 67;
         drawCard(
            ctx,
            210,
            cardY,
            356,
            62,
            6,
            chat.selected ? PALETTE.G4 : PALETTE.G2,
            chat.selected ? PALETTE.G_CARD : PALETTE.G0,
            chat.selected && focusChats ? 1.5 : 1,
         );
         const meta = `(${chat.count}) ${chat.age}`;
         ctx.font = fontSpec(14, 700);
         const metaW = ctx.measureText(meta).width;
         drawText(ctx, meta, 556, cardY + 11, chat.selected ? PALETTE.G4 : PALETTE.G3, fontSpec(14, 700), 'right');

         const textX = chat.selected ? 236 : 222;
         if (chat.selected) drawTriangle(ctx, 222, cardY + 20, 9, PALETTE.G4);
         const nameMaxW = Math.max(40, 556 - metaW - 8 - textX);
         drawText(ctx, chat.name, textX, cardY + 10, chat.selected ? PALETTE.G4 : PALETTE.G3, fontSpec(16, 700), 'left', nameMaxW);

         const preview = chat.preview ? cleanText(chat.preview) : '';
         drawText(ctx, preview, textX, cardY + 35, PALETTE.G3, fontSpec(14, 600), 'left', 556 - textX);
      });
   }

   // Footer hint
   drawText(ctx, 'СВАЙП: ВЫБОР · 1× ТАП: ОТКРЫТЬ · 2×: НАЗАД', 10, 265, PALETTE.G3, fontSpec(13, 600), 'left', 556);
}

function renderThread(ctx: HudCanvas2D, hud: HudData) {
   const thread: HudThread = hud.thread ?? {
      app: 'AYUGRAM',
      chat: 'ЧАТ',
      count: 0,
      canReply: false,
      messages: [],
   };

   const title = `${cleanText(thread.app).toUpperCase()} › ${cleanText(thread.chat).toUpperCase()}`;
   drawText(ctx, title, 10, 8, PALETTE.G4, fontSpec(16, 700), 'left', 390);
   drawText(ctx, `${thread.count} НОВЫХ`, 566, 10, PALETTE.G3, fontSpec(14, 700), 'right');
   drawHLine(ctx, 10, 566, 32, PALETTE.G1);

   // Show 2 most recent messages with large 16px wrapped text (readable on G2 lenses)
   const messages = thread.messages.slice(-2);
   if (messages.length === 0) {
      drawCard(ctx, 10, 40, 556, 174, 6, PALETTE.G2, PALETTE.G0, 1);
      drawText(ctx, 'Нет непрочитанных сообщений', 288, 118, PALETTE.G3, fontSpec(17, 600), 'center', 520);
   } else {
      messages.forEach((msg, idx) => {
         const cardY = 40 + idx * 90;
         drawCard(
            ctx,
            10,
            cardY,
            556,
            84,
            6,
            msg.latest ? PALETTE.G4 : PALETTE.G2,
            msg.latest ? PALETTE.G_CARD : PALETTE.G0,
            msg.latest ? 1.5 : 1,
         );
         const meta = `${cleanText(msg.sender)} · ${cleanText(msg.time)}`;
         drawText(ctx, meta, 22, cardY + 8, msg.latest ? PALETTE.G3 : PALETTE.G3, fontSpec(13, 700), 'left', 400);
         if (msg.latest) {
            drawText(ctx, 'ПОСЛЕДНЕЕ', 554, cardY + 8, PALETTE.G4, fontSpec(13, 700), 'right');
         }
         ctx.font = fontSpec(16, 600);
         const lines = wrapText(ctx, msg.text, 530, 2);
         lines.forEach((line, lIdx) => {
            drawText(ctx, line, 22, cardY + 30 + lIdx * 23, msg.latest ? PALETTE.G4 : PALETTE.G3, fontSpec(16, 600), 'left');
         });
      });
   }

   // Bottom action pill
   drawCard(
      ctx,
      10,
      222,
      556,
      36,
      6,
      thread.canReply ? PALETTE.G4 : PALETTE.G2,
      thread.canReply ? PALETTE.G_CARD : PALETTE.G0,
      thread.canReply ? 1.5 : 1,
   );
   if (thread.canReply) {
      drawDot(ctx, 26, 240, 4.5, PALETTE.G4);
      drawText(ctx, 'УДЕРЖ.: ОТВЕТИТЬ ГОЛОСОМ В ЭТОТ ЧАТ', 40, 231, PALETTE.G4, fontSpec(15, 700), 'left', 514);
   } else {
      drawText(ctx, 'ТОЛЬКО ЧТЕНИЕ · 2× ТАП: НАЗАД', 22, 231, PALETTE.G3, fontSpec(15, 700), 'left', 530);
   }

   drawText(ctx, 'СВАЙП: ПРОКРУТКА · СИНК С ТЕЛЕФОНОМ', 10, 265, PALETTE.G2, fontSpec(13, 600), 'left', 556);
}

function renderVoiceDictate(ctx: HudCanvas2D, hud: HudData) {
   const voice: HudVoice = hud.voice ?? { chat: 'ЧАТ', stage: 'dictating', elapsedSec: 0, text: '' };

   drawDot(ctx, 18, 17, 5, PALETTE.G4);
   drawText(ctx, `ДИКТОВКА › ${cleanText(voice.chat).toUpperCase()}`, 30, 8, PALETTE.G4, fontSpec(16, 700), 'left', 430);
   drawText(ctx, formatDuration(voice.elapsedSec), 566, 9, PALETTE.G4, monoSpec(15, 700), 'right');
   drawHLine(ctx, 10, 566, 32, PALETTE.G1);

   // Vector waveform bars
   drawCard(ctx, 10, 40, 556, 46, 6, PALETTE.G3, PALETTE.G_CARD, 1);
   const barCount = 36;
   const barSpacing = 14;
   const startX = 10 + Math.floor((556 - (barCount - 1) * barSpacing - 6) / 2);
   const centerY = 63;
   const seed = voice.elapsedSec * 7 + voice.text.length * 3;
   for (let i = 0; i < barCount; i++) {
      const dist = Math.abs(i - (barCount - 1) / 2) / ((barCount - 1) / 2);
      const envelope = 1 - dist * 0.62;
      const wave = 0.35 + 0.65 * Math.abs(Math.sin((i + 1) * 0.65 + seed * 0.45));
      const h = Math.max(4, Math.round(30 * envelope * wave));
      const color = dist < 0.35 ? PALETTE.G4 : dist < 0.7 ? PALETTE.G3 : PALETTE.G2;
      roundRectPath(ctx, startX + i * barSpacing, centerY - h / 2, 6, h, 3);
      ctx.fillStyle = color;
      ctx.fill();
   }

   // Live partial text card
   drawCard(ctx, 10, 94, 556, 142, 7, PALETTE.G4, PALETTE.G0, 1.5);
   drawText(ctx, 'РАСПОЗНАВАНИЕ:', 22, 104, PALETTE.G3, fontSpec(13, 700), 'left');
   ctx.font = fontSpec(18, 700);
   const spoken = cleanText(voice.text) || 'Говорите…';
   const wrapped = wrapText(ctx, spoken, 530, 4);
   wrapped.forEach((line, idx) => {
      drawText(ctx, line, 22, 126 + idx * 26, voice.text ? PALETTE.G4 : PALETTE.G3, fontSpec(18, 700), 'left');
   });

   // Bottom safety pill
   drawCard(ctx, 10, 244, 556, 36, 6, PALETTE.G2, PALETTE.G0, 1);
   drawText(ctx, 'ОТПУСТИТЕ ДЛЯ ПРОВЕРКИ · ОТПРАВКА ПО ПОДТВЕРЖДЕНИЮ', 22, 253, PALETTE.G3, fontSpec(13, 700), 'left', 532);
}

function renderVoiceReview(ctx: HudCanvas2D, hud: HudData) {
   const voice: HudVoice = hud.voice ?? { chat: 'ЧАТ', stage: 'review', elapsedSec: 0, text: '' };

   drawText(ctx, `ПРОВЕРКА › ${cleanText(voice.chat).toUpperCase()}`, 10, 8, PALETTE.G4, fontSpec(16, 700), 'left', 360);
   drawText(ctx, 'ЖДУ КОМАНДУ', 566, 10, PALETTE.G3, fontSpec(14, 700), 'right');
   drawHLine(ctx, 10, 566, 32, PALETTE.G1);

   // Thick 2px bright-bordered full-text review card
   drawCard(ctx, 10, 40, 556, 134, 8, PALETTE.G4, PALETTE.G_CARD, 2);
   drawText(ctx, 'РАСПОЗНАННЫЙ ТЕКСТ:', 22, 50, PALETTE.G3, fontSpec(13, 700), 'left');
   const quoted = voice.text ? `«${cleanText(voice.text)}»` : '«…»';
   ctx.font = fontSpec(18, 700);
   const wrapped = wrapText(ctx, quoted, 530, 4);
   wrapped.forEach((line, idx) => {
      drawText(ctx, line, 22, 72 + idx * 25, PALETTE.G4, fontSpec(18, 700), 'left');
   });

   // Two side-by-side action cards
   drawCard(ctx, 10, 184, 272, 70, 7, PALETTE.G4, PALETTE.G_CARD, 1.5);
   drawText(ctx, '«УСТРАИВАЕТ» / 2×', 22, 196, PALETTE.G4, fontSpec(16, 700), 'left', 248);
   drawText(ctx, 'Отправить в AyuGram', 22, 224, PALETTE.G3, fontSpec(14, 600), 'left', 248);

   drawCard(ctx, 294, 184, 272, 70, 7, PALETTE.G2, PALETTE.G0, 1);
   drawText(ctx, '«ЧЕРНОВИК» / 1×', 306, 196, PALETTE.G3, fontSpec(16, 700), 'left', 248);
   drawText(ctx, 'Сохранить черновик', 306, 224, PALETTE.G3, fontSpec(14, 600), 'left', 248);

   // Bottom safety note
   drawText(ctx, 'ОТПРАВКА ТОЛЬКО ПО ЯВНОМУ ПОДТВЕРЖДЕНИЮ', 10, 263, PALETTE.G3, fontSpec(13, 600), 'left', 556);
}

function renderGenericPane(ctx: HudCanvas2D, frame: Frame) {
   const isPulse = frame.mode === 'pulse';
   if (isPulse) {
      drawCard(ctx, 10, 104, 556, 174, 8, PALETTE.G4, PALETTE.G_CARD, 1.5);
      drawText(ctx, frame.title, 24, 118, PALETTE.G4, fontSpec(17, 700), 'left', 528);
      drawHLine(ctx, 24, 552, 144, PALETTE.G1);
      frame.lines.slice(0, 4).forEach((line, idx) => {
         drawText(ctx, line, 24, 156 + idx * 28, PALETTE.G3, fontSpec(16, 600), 'left', 528);
      });
      return;
   }

   const pageTag = frame.pages > 1 ? `${frame.page}/${frame.pages}` : '';
   drawText(ctx, frame.title, 10, 8, PALETTE.G4, fontSpec(16, 700), 'left', pageTag ? 480 : 556);
   if (pageTag && !frame.title.includes(pageTag)) {
      drawText(ctx, pageTag, 566, 10, PALETTE.G3, fontSpec(14, 700), 'right');
   }
   drawHLine(ctx, 10, 566, 32, PALETTE.G1);

   if (frame.mode === 'dashboard' && frame.rightLines && frame.rightLines.length > 0) {
      drawCard(ctx, 10, 40, 212, 198, 6, PALETTE.G2, PALETTE.G0, 1);
      frame.lines.slice(0, 5).forEach((line, idx) => {
         drawText(ctx, line, 20, 52 + idx * 36, idx === 1 ? PALETTE.G4 : PALETTE.G3, fontSpec(15, idx === 1 ? 700 : 600), 'left', 192);
      });
      drawVLine(ctx, 230, 40, 238, PALETTE.G1);
      drawCard(ctx, 238, 40, 328, 198, 6, PALETTE.G2, PALETTE.G0, 1);
      frame.rightLines.slice(0, 5).forEach((line, idx) => {
         drawText(ctx, line, 248, 52 + idx * 36, PALETTE.G3, fontSpec(15, 600), 'left', 308);
      });
   } else {
      const review = frame.review === true;
      drawCard(ctx, 10, 40, 556, 198, 7, review ? PALETTE.G4 : PALETTE.G2, review ? PALETTE.G_CARD : PALETTE.G0, review ? 2 : 1);
      frame.lines.slice(0, 5).forEach((line, idx) => {
         const trimmed = cleanText(line);
         const selected = trimmed.startsWith('›') || trimmed.startsWith('▸') || trimmed.startsWith('>');
         const bodyText = selected ? trimmed.slice(1).trim() : trimmed;
         const rowY = 52 + idx * 36;
         if (selected) {
            drawTriangle(ctx, 22, rowY + 9, 9, PALETTE.G4);
            drawText(ctx, bodyText, 38, rowY, PALETTE.G4, fontSpec(16, 700), 'left', 514);
         } else {
            drawText(ctx, bodyText, 22, rowY, review ? PALETTE.G4 : PALETTE.G3, fontSpec(16, 600), 'left', 530);
         }
      });
   }

   if (frame.footer) {
      drawCard(ctx, 10, 246, 556, 34, 6, PALETTE.G2, PALETTE.G0, 1);
      drawText(ctx, frame.footer, 22, 254, PALETTE.G3, fontSpec(14, 700), 'left', 532);
   }
}

export function renderHudFrame(ctx: HudCanvas2D, frame: Frame | null): void {
   ctx.save();
   ctx.fillStyle = PALETTE.G0;
   ctx.fillRect(0, 0, HUD_WIDTH, HUD_HEIGHT);

   if (!frame || frame.mode === 'idle') {
      ctx.restore();
      return;
   }

   const hud = frame.hud;
   if (hud) {
      switch (hud.kind) {
         case 'dashboard':
            renderDashboard(ctx, hud);
            break;
         case 'tree':
            renderTree(ctx, hud);
            break;
         case 'thread':
            renderThread(ctx, hud);
            break;
         case 'voice_dictate':
            renderVoiceDictate(ctx, hud);
            break;
         case 'voice_review':
            renderVoiceReview(ctx, hud);
            break;
         case 'call':
         case 'queue':
            renderGenericPane(ctx, frame);
            break;
      }
   } else {
      renderGenericPane(ctx, frame);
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
         c = (c & 1) !== 0 ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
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
   let s1 = 1;
   let s2 = 0;
   for (let i = 0; i < bytes.length; i++) {
      s1 = (s1 + bytes[i]!) % 65521;
      s2 = (s2 + s1) % 65521;
   }
   return ((s2 << 16) | s1) >>> 0;
}

function writeUint32BE(out: Uint8Array, offset: number, value: number) {
   out[offset] = (value >>> 24) & 0xff;
   out[offset + 1] = (value >>> 16) & 0xff;
   out[offset + 2] = (value >>> 8) & 0xff;
   out[offset + 3] = value & 0xff;
}

function pngChunk(type: string, data: Uint8Array): Uint8Array {
   const chunk = new Uint8Array(12 + data.length);
   writeUint32BE(chunk, 0, data.length);
   chunk[4] = type.charCodeAt(0);
   chunk[5] = type.charCodeAt(1);
   chunk[6] = type.charCodeAt(2);
   chunk[7] = type.charCodeAt(3);
   chunk.set(data, 8);
   writeUint32BE(chunk, 8 + data.length, crc32(chunk.subarray(4, 8 + data.length)));
   return chunk;
}

function zlibStore(raw: Uint8Array): Uint8Array {
   const maxBlock = 65535;
   const blockCount = Math.max(1, Math.ceil(raw.length / maxBlock));
   const out = new Uint8Array(2 + raw.length + blockCount * 5 + 4);
   out[0] = 0x78; // CMF: deflate, 32K window
   out[1] = 0x01; // FLG: no dict, check bits valid (0x7801 % 31 === 0)
   let inPos = 0;
   let outPos = 2;
   for (let b = 0; b < blockCount; b++) {
      const remaining = raw.length - inPos;
      const len = Math.min(maxBlock, remaining);
      const isFinal = b === blockCount - 1 ? 1 : 0;
      out[outPos++] = isFinal;
      out[outPos++] = len & 0xff;
      out[outPos++] = (len >>> 8) & 0xff;
      const nlen = (~len) & 0xffff;
      out[outPos++] = nlen & 0xff;
      out[outPos++] = (nlen >>> 8) & 0xff;
      out.set(raw.subarray(inPos, inPos + len), outPos);
      inPos += len;
      outPos += len;
   }
   writeUint32BE(out, outPos, adler32(raw));
   return out;
}

/**
 * Pure-TS spec-compliant 8-bit grayscale PNG encoder from 4-bit luminance levels (0..15).
 * Each level is expanded to 0..255 via `level * 17` so 0, 5, 9, 12, 15 -> 0, 85, 153, 204, 255.
 */
export function encodeGrayscalePng(levels: Uint8Array, width: number, height: number): Uint8Array {
   const rowBytes = width + 1;
   const raw = new Uint8Array(rowBytes * height);
   for (let y = 0; y < height; y++) {
      const rowOff = y * rowBytes;
      raw[rowOff] = 0; // filter type 0 (None)
      const srcOff = y * width;
      for (let x = 0; x < width; x++) {
         raw[rowOff + 1 + x] = ((levels[srcOff + x] ?? 0) & 0x0f) * 17;
      }
   }

   const ihdr = new Uint8Array(13);
   writeUint32BE(ihdr, 0, width);
   writeUint32BE(ihdr, 4, height);
   ihdr[8] = 8; // bit depth
   ihdr[9] = 0; // color type: grayscale
   ihdr[10] = 0; // compression
   ihdr[11] = 0; // filter
   ihdr[12] = 0; // interlace

   const sig = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
   const ihdrChunk = pngChunk('IHDR', ihdr);
   const idatChunk = pngChunk('IDAT', zlibStore(raw));
   const iendChunk = pngChunk('IEND', new Uint8Array(0));

   const png = new Uint8Array(sig.length + ihdrChunk.length + idatChunk.length + iendChunk.length);
   let offset = 0;
   png.set(sig, offset); offset += sig.length;
   png.set(ihdrChunk, offset); offset += ihdrChunk.length;
   png.set(idatChunk, offset); offset += idatChunk.length;
   png.set(iendChunk, offset);
   return png;
}

export type PngTileCanvas = {
   getContext(type: '2d'): Pick<CanvasRenderingContext2D, 'createImageData' | 'putImageData'> | null;
   toBlob?: (callback: BlobCallback, type?: string) => void;
};

export async function encodePng(
   tileCanvas: PngTileCanvas | null,
   levels: Uint8Array,
   width: number,
   height: number,
): Promise<Uint8Array> {
   if (tileCanvas && typeof tileCanvas.toBlob === 'function') {
      const ctx = tileCanvas.getContext('2d');
      if (ctx) {
         const img = ctx.createImageData(width, height);
         const data = img.data;
         for (let p = 0, i = 0; p < levels.length && i < data.length; p++, i += 4) {
            const v = ((levels[p] ?? 0) & 0x0f) * 17;
            data[i] = v;
            data[i + 1] = v;
            data[i + 2] = v;
            data[i + 3] = 255;
         }
         ctx.putImageData(img, 0, 0);
         const toBlob = tileCanvas.toBlob.bind(tileCanvas);
         const blob = await new Promise<Blob | null>(resolve => toBlob(resolve, 'image/png'));
         if (blob) return new Uint8Array(await blob.arrayBuffer());
      }
   }
   return encodeGrayscalePng(levels, width, height);
}

export function createBrowserHudTileRenderer(): HudTileRenderer | null {
   if (typeof document === 'undefined') return null;
   const full = document.createElement('canvas');
   full.width = HUD_WIDTH;
   full.height = HUD_HEIGHT;
   const fullCtx = full.getContext('2d', { willReadFrequently: true });
   if (!fullCtx) return null;

   const scratch = document.createElement('canvas');
   scratch.width = TILE_WIDTH;
   scratch.height = TILE_HEIGHT;

   return {
      render(frame: Frame): EncodedTile[] {
         renderHudFrame(fullCtx, frame);
         return TILE_GRID.map(tile => {
            const imageData = fullCtx.getImageData(tile.x, tile.y, tile.w, tile.h);
            const levels = quantizeToGray4(imageData.data);
            const gray4 = packGray4(levels);
            const hash = fnv1a(gray4);
            return {
               id: tile.id,
               name: tile.name,
               hash,
               encodeGray4: () => gray4,
               encodePng: () => encodePng(scratch, levels, tile.w, tile.h),
            };
         });
      },
   };
}
