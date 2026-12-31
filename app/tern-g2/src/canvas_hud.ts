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

const MONO = '"JetBrains Mono", "SFMono-Regular", Menlo, Consolas, ui-monospace, monospace';

function fontSpec(size: number, weight: 500 | 600 | 700 = 500): string {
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
   drawCard(ctx, x, y, 18, 9, 2, outlineColor, PALETTE.G0, 1);
   // Terminal nub
   ctx.fillStyle = outlineColor;
   ctx.fillRect(x + 18, y + 2, 2, 5);
   if (pct !== null && pct > 0) {
      const clamped = Math.max(0, Math.min(100, pct));
      const fillW = Math.max(2, Math.round((14 * clamped) / 100));
      ctx.fillStyle = clamped <= 20 ? PALETTE.G3 : PALETTE.G4;
      ctx.fillRect(x + 2, y + 2, fillW, 5);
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
   drawCard(ctx, x, y, w, h, 5, active ? PALETTE.G3 : PALETTE.G1, active ? PALETTE.G_CARD : PALETTE.G0, 1);

   const meta = `(${chat.count}) · ${chat.age}`;
   ctx.font = fontSpec(10, 600);
   const metaW = ctx.measureText(meta).width;
   drawText(ctx, meta, x + w - 10, y + 8, active ? PALETTE.G3 : PALETTE.G2, fontSpec(10, 600), 'right');

   const textX = active ? x + 22 : x + 10;
   if (active) drawTriangle(ctx, x + 10, y + 13, 7, PALETTE.G4);
   const nameMaxW = Math.max(20, x + w - 10 - metaW - 8 - textX);
   drawText(ctx, chat.name, textX, y + 7, active ? PALETTE.G4 : PALETTE.G3, fontSpec(11, active ? 700 : 600), 'left', nameMaxW);

   const previewMaxW = Math.max(20, x + w - 10 - textX);
   drawText(ctx, chat.preview, textX, y + 23, active ? PALETTE.G3 : PALETTE.G2, fontSpec(10, 500), 'left', previewMaxW);
}

function renderDashboard(ctx: HudCanvas2D, hud: HudData) {
   // --- Left column (x: 0..223) ---
   // Top row: date + battery icon + pct
   drawText(ctx, hud.date, 12, 12, PALETTE.G3, fontSpec(11, 600), 'left', 120);
   const battLabel = hud.battery !== null ? `${hud.battery}%` : '—%';
   ctx.font = fontSpec(11, 600);
   const battW = ctx.measureText(battLabel).width;
   drawText(ctx, battLabel, 210, 12, hud.battery !== null ? PALETTE.G3 : PALETTE.G1, fontSpec(11, 600), 'right');
   drawBatteryIcon(ctx, Math.round(210 - battW - 25), 13, hud.battery);

   // Giant bold clock
   const timeStr = cleanText(hud.time) || '--:--';
   let clockSize = 54;
   ctx.font = fontSpec(clockSize, 700);
   if (ctx.measureText(timeStr).width > 198) {
      clockSize = 44;
      ctx.font = fontSpec(clockSize, 700);
   }
   drawText(ctx, timeStr, 12, 54, PALETTE.G4, fontSpec(clockSize, 700), 'left', 198);

   // Hairline horizontal divider
   drawHLine(ctx, 12, 210, 136, PALETTE.G1);

   // Status row: RTT / offline + unread pill
   const unreadStr = String(hud.unreadTotal);
   ctx.font = fontSpec(10, 700);
   const pillW = Math.max(36, Math.ceil(ctx.measureText(unreadStr).width) + 22);
   const pillX = 210 - pillW;
   const hasUnread = hud.unreadTotal > 0;
   drawCard(ctx, pillX, 144, pillW, 18, 9, hasUnread ? PALETTE.G3 : PALETTE.G1, hasUnread ? PALETTE.G_CARD : PALETTE.G0, 1);
   drawDot(ctx, pillX + 10, 153, 2.5, hasUnread ? PALETTE.G4 : PALETTE.G1);
   drawText(ctx, unreadStr, 210 - 8, 148, hasUnread ? PALETTE.G4 : PALETTE.G2, fontSpec(10, 700), 'right');

   const rttMaxW = Math.max(40, pillX - 18);
   drawText(ctx, hud.rtt, 12, 148, hud.online ? PALETTE.G3 : PALETTE.G2, fontSpec(11, 600), 'left', rttMaxW);

   // Bordered telemetry card (x: 10, y: 176, w: 202, h: 100, r: 6)
   drawCard(ctx, 10, 176, 202, 100, 6, PALETTE.G1, PALETTE.G0, 1);
   drawText(ctx, 'WEEK USAGE', 18, 187, PALETTE.G2, fontSpec(9, 600), 'left');
   const weekText = hud.weekPct !== null ? `${hud.weekPct}%` : '—';
   drawText(ctx, weekText, 204, 182, PALETTE.G4, fontSpec(15, 700), 'right');

   // Real filled progress bar (x: 18, y: 204, w: 186, h: 6)
   drawCard(ctx, 18, 204, 186, 6, 3, PALETTE.G1, PALETTE.G0, 1);
   if (hud.weekPct !== null && hud.weekPct > 0) {
      const clamped = Math.max(0, Math.min(100, hud.weekPct));
      const fillW = Math.max(4, Math.round((184 * clamped) / 100));
      roundRectPath(ctx, 19, 205, fillW, 4, 2);
      ctx.fillStyle = PALETTE.G4;
      ctx.fill();
   }

   // Breakdown line
   drawText(ctx, hud.limitsSub || '—', 18, 217, PALETTE.G2, fontSpec(10, 500), 'left', 186);

   // Hairline divider inside telemetry card
   drawHLine(ctx, 18, 204, 236, PALETTE.G1);

   // Bottom row: USDT + OMP/AGY counts
   const countsStr = `OMP ${hud.ompCount} · AGY ${hud.agyCount}`;
   ctx.font = fontSpec(10, 600);
   const countsW = ctx.measureText(countsStr).width;
   drawText(ctx, countsStr, 204, 249, PALETTE.G3, fontSpec(10, 600), 'right', 96);

   drawText(ctx, 'USDT', 18, 250, PALETTE.G2, fontSpec(9, 600), 'left');
   const usdtMaxW = Math.max(32, 204 - Math.min(countsW, 96) - 6 - 46);
   drawText(ctx, hud.usdtRub || '—', 46, 246, PALETTE.G4, fontSpec(13, 700), 'left', usdtMaxW);

   // --- Vertical hairline divider ---
   drawVLine(ctx, 223, 12, 276, PALETTE.G1);

   // --- Right column (x: 234..566, w: 332) ---
   // Sessions header
   drawText(ctx, 'TERN · СЕССИИ', 234, 12, PALETTE.G3, fontSpec(11, 700), 'left', 210);
   const sessBadge = hud.waitingCount > 0 ? `${hud.waitingCount} ЖДЁТ` : 'LIVE';
   const sessBadgeColor = hud.waitingCount > 0 ? PALETTE.G4 : (hud.online ? PALETTE.G2 : PALETTE.G1);
   drawText(ctx, sessBadge, 566, 13, sessBadgeColor, fontSpec(10, hud.waitingCount > 0 ? 700 : 600), 'right');

   // Bordered sessions card (x: 234, y: 30, w: 332, h: 52, r: 5)
   drawCard(ctx, 234, 30, 332, 52, 5, hud.waitingCount > 0 ? PALETTE.G2 : PALETTE.G1, PALETTE.G0, 1);
   const sessions = hud.sessions.slice(0, 2);
   if (sessions.length === 0) {
      drawDot(ctx, 248, 56, 3, PALETTE.G1);
      drawText(ctx, 'IDLE · Нет активных задач', 258, 50, PALETTE.G2, fontSpec(11, 500), 'left', 298);
   } else {
      sessions.forEach((sess, idx) => {
         const rowY = sessions.length === 1 ? 50 : (idx === 0 ? 40 : 61);
         drawDot(ctx, 246, rowY + 5, 3, sess.urgent ? PALETTE.G4 : PALETTE.G2);
         const harness = cleanText(sess.harness) || 'AI';
         drawText(ctx, harness, 256, rowY + 1, sess.urgent ? PALETTE.G4 : PALETTE.G3, fontSpec(10, 700), 'left', 32);

         const state = cleanText(sess.state);
         ctx.font = fontSpec(10, 700);
         const stateW = ctx.measureText(state).width;
         drawText(ctx, state, 556, rowY + 1, sess.urgent ? PALETTE.G4 : PALETTE.G2, fontSpec(10, 700), 'right');

         const nameMaxW = Math.max(40, 556 - stateW - 10 - 290);
         drawText(ctx, sess.name, 290, rowY, sess.urgent ? PALETTE.G4 : PALETTE.G3, fontSpec(11, 500), 'left', nameMaxW);
      });
   }

   // AyuGram header
   const chatCountLabel = `AYUGRAM · ${hud.chats.length} ${pluralChats(hud.chats.length)}`;
   drawText(ctx, chatCountLabel, 234, 92, PALETTE.G3, fontSpec(11, 700), 'left', 240);
   drawText(ctx, 'СИНК', 566, 94, PALETTE.G2, fontSpec(9, 600), 'right');

   // 3 bordered chat cards or clean empty state
   const chats = hud.chats.slice(0, 3);
   if (chats.length === 0) {
      drawCard(ctx, 234, 110, 332, 128, 5, PALETTE.G1, PALETTE.G0, 1);
      drawText(ctx, 'AyuGram · Новых сообщений нет', 400, 158, PALETTE.G2, fontSpec(11, 600), 'center', 310);
      drawText(ctx, 'Удержание: дерево уведомлений', 400, 178, PALETTE.G1, fontSpec(10, 500), 'center', 310);
   } else {
      const selected = Math.min(hud.selectedChat, chats.length - 1);
      chats.forEach((chat, idx) => {
         const cardY = 110 + idx * 44;
         renderChatCard(ctx, chat, 234, cardY, 332, 40, idx === selected);
      });
   }

   // Bottom bordered delivery / gesture bar (x: 234, y: 244, w: 332, h: 32, r: 5)
   if (hud.delivery) {
      drawCard(ctx, 234, 244, 332, 32, 5, PALETTE.G3, PALETTE.G_CARD, 1);
      const appText = cleanText(hud.delivery.app);
      ctx.font = fontSpec(10, 700);
      const appW = Math.min(126, ctx.measureText(appText).width);
      drawText(ctx, appText, 244, 255, PALETTE.G4, fontSpec(10, 700), 'left', 126);
      const bodyX = 244 + appW + 10;
      const bodyMaxW = Math.max(40, 556 - bodyX);
      drawText(ctx, hud.delivery.text, bodyX, 255, PALETTE.G3, fontSpec(10, 500), 'left', bodyMaxW);
   } else {
      drawCard(ctx, 234, 244, 332, 32, 5, PALETTE.G1, PALETTE.G0, 1);
      drawText(ctx, 'Hold: Уведомления · 2×: Обновить', 244, 255, PALETTE.G2, fontSpec(10, 500), 'left', 312);
   }
}

function renderTree(ctx: HudCanvas2D, hud: HudData) {
   const tree: HudTree = hud.tree ?? { level: 'apps', apps: [], chats: [] };

   // Header + hairline
   drawText(ctx, 'УВЕДОМЛЕНИЯ · ДЕРЕВО', 12, 12, PALETTE.G4, fontSpec(12, 700), 'left', 400);
   drawText(ctx, 'LIVE SYNC ✓', 564, 14, PALETTE.G3, fontSpec(10, 600), 'right');
   drawHLine(ctx, 12, 564, 32, PALETTE.G1);

   // Vertical divider between apps (w:176) and chats (w:356)
   drawVLine(ctx, 198, 42, 254, PALETTE.G1);

   // Left column: Apps
   drawText(ctx, 'ПРИЛОЖЕНИЯ', 12, 42, PALETTE.G2, fontSpec(9, 600), 'left');
   const apps = tree.apps.slice(0, 3);
   if (apps.length === 0) {
      drawCard(ctx, 12, 58, 176, 188, 6, PALETTE.G1, PALETTE.G0, 1);
      drawText(ctx, 'Уведомлений нет', 100, 146, PALETTE.G2, fontSpec(10, 500), 'center', 160);
   } else {
      apps.forEach((app, idx) => {
         const cardY = 58 + idx * 66;
         const focusApps = tree.level === 'apps';
         drawCard(
            ctx,
            12,
            cardY,
            176,
            58,
            6,
            app.active ? PALETTE.G3 : PALETTE.G1,
            app.active ? PALETTE.G_CARD : PALETTE.G0,
            app.active && focusApps ? 1.5 : 1,
         );
         const labelX = app.active ? 34 : 22;
         if (app.active) drawTriangle(ctx, 22, cardY + 19, 7, PALETTE.G4);
         drawText(ctx, app.label, labelX, cardY + 12, app.active ? PALETTE.G4 : PALETTE.G3, fontSpec(12, app.active ? 700 : 600), 'left', 178 - labelX);
         drawText(ctx, app.sub, labelX, cardY + 34, app.active ? PALETTE.G3 : PALETTE.G2, fontSpec(10, 500), 'left', 178 - labelX);
      });
   }

   // Right column: Chats for active app
   const activeApp = apps.find(a => a.active) ?? apps[0];
   const rightHeader = activeApp ? `${cleanText(activeApp.label).toUpperCase()}  ›  ЧАТЫ` : 'ЧАТЫ';
   drawText(ctx, rightHeader, 208, 42, PALETTE.G3, fontSpec(9, 600), 'left', 356);

   const chats = tree.chats.slice(0, 3);
   if (chats.length === 0) {
      drawCard(ctx, 208, 58, 356, 188, 6, PALETTE.G1, PALETTE.G0, 1);
      drawText(ctx, 'Нет активных чатов', 386, 146, PALETTE.G2, fontSpec(11, 500), 'center', 330);
   } else {
      const focusChats = tree.level === 'chats';
      chats.forEach((chat, idx) => {
         const cardY = 58 + idx * 66;
         drawCard(
            ctx,
            208,
            cardY,
            356,
            58,
            6,
            chat.selected ? PALETTE.G3 : PALETTE.G1,
            chat.selected ? PALETTE.G_CARD : PALETTE.G0,
            chat.selected && focusChats ? 1.5 : 1,
         );
         const meta = `[${chat.count} сообщ.] · ${chat.age}`;
         ctx.font = fontSpec(10, 600);
         const metaW = ctx.measureText(meta).width;
         drawText(ctx, meta, 554, cardY + 13, chat.selected ? PALETTE.G3 : PALETTE.G2, fontSpec(10, 600), 'right');

         const textX = chat.selected ? 232 : 220;
         if (chat.selected) drawTriangle(ctx, 220, cardY + 19, 7, PALETTE.G4);
         const nameMaxW = Math.max(40, 554 - metaW - 8 - textX);
         drawText(ctx, chat.name, textX, cardY + 12, chat.selected ? PALETTE.G4 : PALETTE.G3, fontSpec(12, chat.selected ? 700 : 600), 'left', nameMaxW);

         const preview = chat.preview ? `«${cleanText(chat.preview)}»` : '';
         drawText(ctx, preview, textX, cardY + 34, chat.selected ? PALETTE.G3 : PALETTE.G2, fontSpec(10, 500), 'left', 554 - textX);
      });
   }

   // Footer hint
   drawText(ctx, 'СВАЙП: ВЫБОР  ·  1× ТАП: ОТКРЫТЬ  ·  2× ТАП: НАЗАД', 12, 266, PALETTE.G2, fontSpec(9, 500), 'left', 552);
}

function renderThread(ctx: HudCanvas2D, hud: HudData) {
   const thread: HudThread = hud.thread ?? {
      app: 'AYUGRAM',
      chat: 'ЧАТ',
      count: 0,
      canReply: false,
      messages: [],
   };

   const title = `${cleanText(thread.app).toUpperCase()}  ›  ${cleanText(thread.chat).toUpperCase()}`;
   drawText(ctx, title, 12, 12, PALETTE.G4, fontSpec(12, 700), 'left', 370);
   drawText(ctx, `${thread.count} НОВЫХ · СИНК`, 564, 14, PALETTE.G3, fontSpec(10, 600), 'right');
   drawHLine(ctx, 12, 564, 32, PALETTE.G1);

   const messages = thread.messages.slice(-3);
   if (messages.length === 0) {
      drawCard(ctx, 12, 42, 552, 174, 6, PALETTE.G1, PALETTE.G0, 1);
      drawText(ctx, 'Нет непрочитанных сообщений', 288, 122, PALETTE.G2, fontSpec(11, 500), 'center', 520);
   } else {
      messages.forEach((msg, idx) => {
         const cardY = 42 + idx * 60;
         drawCard(
            ctx,
            12,
            cardY,
            552,
            54,
            6,
            msg.latest ? PALETTE.G3 : PALETTE.G1,
            msg.latest ? PALETTE.G_CARD : PALETTE.G0,
            1,
         );
         const meta = `${cleanText(msg.sender)} · ${cleanText(msg.time)}`;
         drawText(ctx, meta, 24, cardY + 9, msg.latest ? PALETTE.G3 : PALETTE.G2, fontSpec(10, 500), 'left', 420);
         if (msg.latest) {
            drawText(ctx, 'ПОСЛЕДНЕЕ', 552, cardY + 9, PALETTE.G4, fontSpec(9, 700), 'right');
         }
         drawText(ctx, msg.text, 24, cardY + 28, msg.latest ? PALETTE.G4 : PALETTE.G3, fontSpec(12, 500), 'left', 528);
      });
   }

   // Bottom action pill
   drawCard(
      ctx,
      12,
      224,
      552,
      32,
      6,
      thread.canReply ? PALETTE.G3 : PALETTE.G1,
      thread.canReply ? PALETTE.G_CARD : PALETTE.G0,
      1,
   );
   if (thread.canReply) {
      drawDot(ctx, 26, 240, 3.5, PALETTE.G4);
      drawText(ctx, 'УДЕРЖ.: ОТВЕТИТЬ ГОЛОСОМ В ЭТОТ ЧАТ', 38, 235, PALETTE.G4, fontSpec(10, 700), 'left', 514);
   } else {
      drawText(ctx, 'ТОЛЬКО ЧТЕНИЕ  ·  2× ТАП: НАЗАД', 24, 235, PALETTE.G2, fontSpec(10, 600), 'left', 528);
   }

   drawText(ctx, 'СВАЙП: ПРОКРУТКА  ·  ОТВЕТ С ТЕЛЕФОНА СИНХРОНИЗИРУЕТСЯ', 12, 266, PALETTE.G1, fontSpec(9, 500), 'left', 552);
}

function renderVoiceDictate(ctx: HudCanvas2D, hud: HudData) {
   const voice: HudVoice = hud.voice ?? { chat: 'ЧАТ', stage: 'dictating', elapsedSec: 0, text: '' };

   drawDot(ctx, 18, 18, 4, PALETTE.G4);
   drawText(ctx, `ДИКТОВКА  ›  ${cleanText(voice.chat).toUpperCase()}`, 28, 12, PALETTE.G4, fontSpec(12, 700), 'left', 430);
   drawText(ctx, formatDuration(voice.elapsedSec), 564, 13, PALETTE.G4, fontSpec(11, 700), 'right');
   drawHLine(ctx, 12, 564, 32, PALETTE.G1);

   // Vector waveform bars
   drawCard(ctx, 12, 44, 552, 48, 6, PALETTE.G2, PALETTE.G_CARD, 1);
   const barCount = 36;
   const barSpacing = 14;
   const startX = 12 + Math.floor((552 - (barCount - 1) * barSpacing - 6) / 2);
   const centerY = 68;
   const seed = voice.elapsedSec * 7 + voice.text.length * 3;
   for (let i = 0; i < barCount; i++) {
      const dist = Math.abs(i - (barCount - 1) / 2) / ((barCount - 1) / 2);
      const envelope = 1 - dist * 0.62;
      const wave = 0.35 + 0.65 * Math.abs(Math.sin((i + 1) * 0.65 + seed * 0.45));
      const h = Math.max(4, Math.round(32 * envelope * wave));
      const color = dist < 0.35 ? PALETTE.G4 : dist < 0.7 ? PALETTE.G3 : PALETTE.G2;
      roundRectPath(ctx, startX + i * barSpacing, centerY - h / 2, 6, h, 3);
      ctx.fillStyle = color;
      ctx.fill();
   }

   // Live partial text card
   drawCard(ctx, 12, 102, 552, 128, 7, PALETTE.G3, PALETTE.G0, 1);
   drawText(ctx, 'РАСПОЗНАВАНИЕ:', 24, 114, PALETTE.G2, fontSpec(9, 600), 'left');
   ctx.font = fontSpec(15, 600);
   const spoken = cleanText(voice.text) || 'Говорите…';
   const wrapped = wrapText(ctx, spoken, 524, 4);
   wrapped.forEach((line, idx) => {
      drawText(ctx, line, 24, 134 + idx * 22, voice.text ? PALETTE.G4 : PALETTE.G2, fontSpec(15, 600), 'left');
   });

   // Bottom safety pill
   drawCard(ctx, 12, 242, 552, 32, 6, PALETTE.G1, PALETTE.G0, 1);
   drawText(ctx, 'ОТПУСТИТЕ ДЛЯ ПРОВЕРКИ  ·  ОТПРАВКА ТОЛЬКО ПОСЛЕ ПОДТВЕРЖДЕНИЯ', 24, 253, PALETTE.G2, fontSpec(9, 600), 'left', 528);
}

function renderVoiceReview(ctx: HudCanvas2D, hud: HudData) {
   const voice: HudVoice = hud.voice ?? { chat: 'ЧАТ', stage: 'review', elapsedSec: 0, text: '' };

   drawText(ctx, `ПРОВЕРКА ОТВЕТА  ›  ${cleanText(voice.chat).toUpperCase()}`, 12, 12, PALETTE.G4, fontSpec(12, 700), 'left', 360);
   drawText(ctx, 'REVIEW · ЖДУ КОМАНДУ', 564, 14, PALETTE.G3, fontSpec(10, 600), 'right');
   drawHLine(ctx, 12, 564, 32, PALETTE.G1);

   // Thick 2px bright-bordered full-text review card
   drawCard(ctx, 12, 42, 552, 130, 8, PALETTE.G4, PALETTE.G_CARD, 2);
   drawText(ctx, 'РАСПОЗНАННЫЙ ТЕКСТ:', 26, 55, PALETTE.G2, fontSpec(9, 600), 'left');
   const quoted = voice.text ? `«${cleanText(voice.text)}»` : '«…»';
   ctx.font = fontSpec(16, 700);
   const wrapped = wrapText(ctx, quoted, 520, 4);
   wrapped.forEach((line, idx) => {
      drawText(ctx, line, 26, 76 + idx * 22, PALETTE.G4, fontSpec(16, 700), 'left');
   });

   // Two side-by-side action cards
   drawCard(ctx, 12, 184, 268, 66, 7, PALETTE.G3, PALETTE.G_CARD, 1.5);
   drawText(ctx, '«УСТРАИВАЕТ» / 2×: Отпр', 24, 198, PALETTE.G4, fontSpec(11, 700), 'left', 244);
   drawText(ctx, 'Отправить в AyuGram (RemoteInput)', 24, 222, PALETTE.G3, fontSpec(10, 500), 'left', 244);

   drawCard(ctx, 296, 184, 268, 66, 7, PALETTE.G1, PALETTE.G0, 1);
   drawText(ctx, '«ЧЕРНОВИК» / 1×: Черновик', 308, 198, PALETTE.G3, fontSpec(11, 700), 'left', 244);
   drawText(ctx, 'Сохранить черновик в чат AyuGram', 308, 222, PALETTE.G2, fontSpec(10, 500), 'left', 244);

   // Bottom safety note
   drawText(ctx, 'БЕЗ СЛУЧАЙНЫХ ОТПРАВОК — ОТПРАВКА ТОЛЬКО ПО ЯВНОМУ ПОДТВЕРЖДЕНИЮ', 12, 264, PALETTE.G2, fontSpec(9, 500), 'left', 552);
}

function renderGenericPane(ctx: HudCanvas2D, frame: Frame) {
   const isPulse = frame.mode === 'pulse';
   if (isPulse) {
      drawCard(ctx, 12, 124, 552, 152, 8, PALETTE.G3, PALETTE.G_CARD, 1.5);
      drawText(ctx, frame.title, 26, 140, PALETTE.G4, fontSpec(13, 700), 'left', 524);
      drawHLine(ctx, 26, 550, 162, PALETTE.G1);
      frame.lines.slice(0, 4).forEach((line, idx) => {
         drawText(ctx, line, 26, 174 + idx * 22, PALETTE.G3, fontSpec(12, 500), 'left', 524);
      });
      return;
   }

   const pageTag = frame.pages > 1 ? `${frame.page}/${frame.pages}` : '';
   drawText(ctx, frame.title, 12, 12, PALETTE.G4, fontSpec(12, 700), 'left', pageTag ? 480 : 552);
   if (pageTag && !frame.title.includes(pageTag)) {
      drawText(ctx, pageTag, 564, 14, PALETTE.G2, fontSpec(10, 600), 'right');
   }
   drawHLine(ctx, 12, 564, 32, PALETTE.G1);

   if (frame.mode === 'dashboard' && frame.rightLines && frame.rightLines.length > 0) {
      drawCard(ctx, 12, 42, 212, 198, 6, PALETTE.G1, PALETTE.G0, 1);
      frame.lines.slice(0, 6).forEach((line, idx) => {
         drawText(ctx, line, 22, 54 + idx * 30, idx === 1 ? PALETTE.G4 : PALETTE.G3, fontSpec(11, idx === 1 ? 700 : 500), 'left', 192);
      });
      drawVLine(ctx, 232, 42, 240, PALETTE.G1);
      drawCard(ctx, 242, 42, 322, 198, 6, PALETTE.G1, PALETTE.G0, 1);
      frame.rightLines.slice(0, 6).forEach((line, idx) => {
         drawText(ctx, line, 252, 54 + idx * 30, PALETTE.G3, fontSpec(11, 500), 'left', 302);
      });
   } else {
      const review = frame.review === true;
      drawCard(ctx, 12, 42, 552, 198, 7, review ? PALETTE.G4 : PALETTE.G1, review ? PALETTE.G_CARD : PALETTE.G0, review ? 2 : 1);
      frame.lines.slice(0, 6).forEach((line, idx) => {
         const trimmed = cleanText(line);
         const selected = trimmed.startsWith('›') || trimmed.startsWith('▸') || trimmed.startsWith('>');
         const bodyText = selected ? trimmed.slice(1).trim() : trimmed;
         const rowY = 56 + idx * 30;
         if (selected) {
            drawTriangle(ctx, 24, rowY + 6, 7, PALETTE.G4);
            drawText(ctx, bodyText, 38, rowY, PALETTE.G4, fontSpec(12, 700), 'left', 514);
         } else {
            drawText(ctx, bodyText, 24, rowY, review ? PALETTE.G4 : PALETTE.G3, fontSpec(12, 500), 'left', 528);
         }
      });
   }

   if (frame.footer) {
      drawCard(ctx, 12, 248, 552, 28, 5, PALETTE.G1, PALETTE.G0, 1);
      drawText(ctx, frame.footer, 24, 257, PALETTE.G2, fontSpec(10, 500), 'left', 528);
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
