import type { AudioEventPayload, LaunchSource } from '@evenrealities/even_hub_sdk';
import { getTextWidth } from '@evenrealities/pretext';
import { renderHudFrame, type HudCanvas2D } from './canvas_hud';
import type { G2PttController, PttContext } from './ptt';
import {
   HttpError, type FocusCard, type Frame, type FrameListItem, type Gesture, type GestureMeta,
   type GestureResponse, type HudSession, type InputSource, type Link, type MenuItemSpec,
   type Mode, type PluginScreen, type Status, type Wear,
} from './protocol';
import type { TraceRingBuffer, TraceStateFlags } from './trace';

export type DeviceKind = 'glasses' | 'ring' | 'unknown';
export type Device = {
   sn: string;
   wear: Wear;
   battery: number | null;
   kind?: DeviceKind;
};

export type Page = {
   snapshot(): Promise<Device | null>;
   start(initialFrame?: Frame | null): Promise<boolean>;
   show(frame: Frame | null): Promise<boolean | 'deferred'>;
   exit(): void;
   waitForIdle?(): Promise<void>;
   setAudioActive?(active: boolean): void;
};

export type Topology = 'blank' | 'home' | 'ayugram' | 'list' | 'question' | 'full' | 'pulse';

export type ContainerSpec = {
   id: number;
   name: string;
   x: number;
   y: number;
   w: number;
   h: number;
   textColor: number;
   capture: boolean;
   border: boolean;
   borderWidth: number;
   borderColor: number;
   borderRadius: number;
   paddingLength: number;
   content: string;
};

export type ListContainerSpec = {
   id: number;
   name: string;
   x: number;
   y: number;
   w: number;
   h: number;
   capture: boolean;
   selectBorder: boolean;
   itemWidth: number;
   items: FrameListItem[];
};

export type ImageContainerSpec = {
   id: number;
   name: string;
   x: number;
   y: number;
   w: number;
   h: number;
   asset: 'terminal';
};

export type PageLayout = {
   topology: Topology;
   screen: PluginScreen;
   review: boolean;
   containers: ContainerSpec[];
   lists: ListContainerSpec[];
   images: ImageContainerSpec[];
   menuItems: MenuItemSpec[];
};

export type LensAction = 'up' | 'down' | 'select' | 'double' | 'hold_start' | 'hold_end' | 'menu';

export const BASE_MENU_ITEMS: readonly MenuItemSpec[] = [
   { id: 1, name: 'Домой' },
   { id: 2, name: 'Запросы' },
   { id: 3, name: 'Сессии' },
   { id: 4, name: 'Уведомления' },
   { id: 5, name: 'Carly' },
];

export const CALL_MENU_ITEMS: readonly MenuItemSpec[] = [
   ...BASE_MENU_ITEMS,
   { id: 6, name: 'Микрофон' },
   { id: 7, name: 'Завершить звонок' },
];

function canProject(wear: Wear): boolean {
   return wear === 'worn' || wear === 'off';
}

const FRESH = 3000;
const HOLD_WATCHDOG_MS = 35_000;
export const ACTIVE_POLL_MS = 1000;
export const IDLE_POLL_MS = 5000;
export const WIDTH = 544;
export const FOCUS_CARD_WIDTH = 216;
export const FOCUS_CARD_INSET = 16; // 2 * (borderWidth:1 + paddingLength:7)
export const REVIEW_INSET = 28; // 2 * (borderWidth:2 + paddingLength:12)
export const HOME_LIST_WIDTH = 296;
export const MAX_ROWS = 4;
const MAX_PULSE_ROWS = 3;

// Strip emoji (> U+FFFF pictographs), variation selectors, ZWJ, PUA Nerd Font glyphs,
// and control/line-separator characters BEFORE pixel-width calculation so lenses never render tofu (□).
const TOFU_RE = /[\uFE00-\uFE0F\u200D\u20E3\uE000-\uF8FF\u{F0000}-\u{FFFFD}\u{100000}-\u{10FFFD}\u{1F1E6}-\u{1F1FF}]|\p{Extended_Pictographic}/gu;

export function stripTofu(text: string): string {
   return text
      .replace(TOFU_RE, '')
      .replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, ' ')
      .replace(/ {2,}/g, ' ')
      .trim();
}

// Clamp by pixel width using @evenrealities/pretext without splitting Unicode surrogate pairs.
export function clampRow(text: string, maxWidth: number, suffix = ''): string {
   const clean = stripTofu(text);
   const cleanSuffix = suffix ? suffix.replace(TOFU_RE, '') : '';
   if (getTextWidth(clean + cleanSuffix) <= maxWidth) return clean + cleanSuffix;
   const chars = Array.from(clean);
   let lo = 0;
   let hi = chars.length;
   while (lo < hi) {
      const mid = Math.ceil((lo + hi) / 2);
      if (getTextWidth(chars.slice(0, mid).join('') + '…' + cleanSuffix) <= maxWidth) lo = mid;
      else hi = mid - 1;
   }
   const candidate = chars.slice(0, lo).join('') + '…' + cleanSuffix;
   if (getTextWidth(candidate) <= maxWidth) return candidate;
   const tail = Array.from('…' + cleanSuffix);
   let end = tail.length;
   while (end > 0 && getTextWidth(tail.slice(0, end).join('')) > maxWidth) end--;
   return tail.slice(0, end).join('');
}

function formatHeader(title: string, page: number, pages: number, maxWidth = WIDTH): string {
   const pageTag = `${page}/${pages}`;
   const cleanTitle = stripTofu(title);
   const showCounter = pages > 1 && page > 0 && page <= pages && !cleanTitle.includes(pageTag);
   return clampRow(cleanTitle, maxWidth, showCounter ? `  ${pageTag}` : '');
}

function formatLines(lines: readonly string[], maxRows: number, maxWidth: number): string {
   return lines.slice(0, maxRows).map(line => clampRow(line, maxWidth)).join('\n');
}

function isCallActive(frame: Frame | null): boolean {
   if (!frame) return false;
   return frame.mode === 'call' || frame.screen === 'call' || frame.audioPolicy?.carlyCallActive === true;
}

export function resolveMenuItems(frame: Frame | null): MenuItemSpec[] {
   if (frame?.menuItems && frame.menuItems.length > 0) {
      const seen = new Set<number>();
      const valid: MenuItemSpec[] = [];
      for (const item of frame.menuItems) {
         if (!Number.isSafeInteger(item.id) || item.id < 1 || item.id > 7 || seen.has(item.id)) continue;
         const name = stripTofu(item.name);
         if (!name || new TextEncoder().encode(name).length > 32) continue;
         seen.add(item.id);
         valid.push({ id: item.id, name });
         if (valid.length >= 7) break;
      }
      if (valid.length > 0) return valid;
   }
   return (isCallActive(frame) ? CALL_MENU_ITEMS : BASE_MENU_ITEMS).map(m => ({ ...m }));
}

export function resolveScreen(frame: Frame | null): PluginScreen {
   if (!frame || frame.mode === 'idle' || frame.screen === 'idle') return 'idle';
   if (frame.screen) return frame.screen;
   if (frame.mode === 'learn' || frame.hud?.kind === 'learn') return 'learn';
   if (frame.review === true || frame.hud?.kind === 'voice_review') return 'review';
   if (frame.hud?.kind === 'voice_dictate') return 'dictation';
   if (frame.hud?.kind === 'thread') return 'thread';
   if (frame.hud?.kind === 'tree') return 'ayugram';
   if (frame.mode === 'call' || frame.hud?.kind === 'call') return 'call';
   if (frame.mode === 'pulse') return 'pulse';
   if (frame.mode === 'queue' || frame.hud?.kind === 'queue') return 'queue';
   if (frame.mode === 'telegram') return 'thread';
   return 'home';
}

function sessionRank(s: HudSession): number {
   if (s.status === 'waiting') return 0;
   if (s.status === 'blocked') return 1;
   if (s.status === 'working') return 2;
   const upper = s.state.toUpperCase();
   if (s.urgent || upper.includes('ЖДЁТ') || upper.includes('WAIT')) return 0;
   if (upper.includes('БЛОК') || upper.includes('BLOCK')) return 1;
   return 2;
}

function visibleSessions(frame: Frame): HudSession[] {
   const raw = frame.sessions ?? frame.hud?.sessions ?? [];
   return raw
      .filter(s => s.origin !== 'agent_spawned')
      .slice()
      .sort((a, b) => sessionRank(a) - sessionRank(b));
}

function formatAgeMinutes(sinceMs?: number): string {
   if (sinceMs === undefined || !Number.isFinite(sinceMs) || sinceMs <= 0) return '';
   const mins = Math.max(0, Math.floor((Date.now() - sinceMs) / 60_000));
   if (mins < 60) return `${mins}м`;
   return `${Math.floor(mins / 60)}ч`;
}

function resolveFocusCard(frame: Frame): FocusCard {
   if (frame.focusCard) return frame.focusCard;
   const sessions = visibleSessions(frame);
   const top = sessions[0];
   if (top) {
      const rank = sessionRank(top);
      const status = rank === 0 ? 'ЖДЁТ' : rank === 1 ? 'БЛОК' : 'РАБОТА';
      const title = stripTofu(top.title ?? top.name);
      const age = formatAgeMinutes(top.stateSince ?? top.turnStartedAt);
      const headerParts = [stripTofu(top.harness), title, age].filter(Boolean);
      const detail = stripTofu(top.activity ?? (rank === 0 ? 'Нужен ответ' : top.state));
      const hint = frame.audioPolicy?.pttAllowed ? 'Удерж.: Carly' : 'Свайп: выбор';
      const card: FocusCard = { status, header: headerParts.join(' · '), detail, hint };
      if (top.id) card.sessionId = top.id;
      return card;
   }
   const waiting = frame.hud?.waitingCount ?? 0;
   const status = waiting > 0 ? 'ЖДЁТ' : 'тихо';
   return {
      status,
      header: waiting > 0 ? `Запросов: ${waiting}` : 'Нет срочных задач',
      detail: waiting > 0 ? 'Откройте Запросы' : 'Всё под контролем',
      hint: frame.audioPolicy?.pttAllowed ? 'Удерж.: Carly' : 'Свайп: выбор',
   };
}

function sanitizeHint(hint: string | undefined, fallback: string): string {
   const clean = hint ? stripTofu(hint) : '';
   if (!clean || /2×\s*:\s*обн/i.test(clean) || /usdt/i.test(clean)) return fallback;
   return clean;
}

function buildHomeListItems(frame: Frame): FrameListItem[] {
   // Installed protocol 1: the phone owns the order, labels and targets.
   // An empty list must not resurrect synthetic actions from legacy HUD data.
   if (frame.protocol === 1 && !frame.listItems?.length) return [];
   if (frame.listItems && frame.listItems.length > 0) {
      return frame.listItems.map(item => ({
         ...item,
         label: clampRow(item.label, HOME_LIST_WIDTH - 24),
      }));
   }
   const items: FrameListItem[] = [];
   const unread = frame.hud?.unreadTotal ?? frame.hud?.chats.reduce((acc, c) => acc + c.count, 0) ?? 0;
   items.push({
      id: 'ayugram',
      targetId: 'ayugram',
      label: clampRow(unread > 0 ? `AyuGram (${unread})` : 'AyuGram', HOME_LIST_WIDTH - 24),
   });
   if (frame.hud?.delivery) {
      const app = stripTofu(frame.hud.delivery.app) || 'Доставка';
      items.push({
         id: 'delivery',
         targetId: 'delivery',
         label: clampRow(app, HOME_LIST_WIDTH - 24),
      });
   }
   const waiting = frame.hud?.waitingCount ?? visibleSessions(frame).filter(s => sessionRank(s) === 0).length;
   items.push({
      id: 'queue',
      targetId: 'queue',
      label: clampRow(waiting > 0 ? `Запросы Tern (${waiting})` : 'Запросы Tern', HOME_LIST_WIDTH - 24),
   });
   items.push({
      id: 'sessions',
      targetId: 'sessions',
      label: 'Сессии',
   });
   items.push({
      id: 'carly',
      targetId: 'carly',
      label: isCallActive(frame) ? 'Carly · звонок' : 'Carly',
   });
   return items;
}

function buildAyugramListItems(frame: Frame): FrameListItem[] {
   if (frame.protocol === 1 && !frame.listItems?.length) return [];
   if (frame.listItems && frame.listItems.length > 0) {
      return frame.listItems.map(item => ({
         ...item,
         label: clampRow(item.label, HOME_LIST_WIDTH - 24),
      }));
   }
   const treeChats = frame.hud?.tree?.chats ?? [];
   if (treeChats.length > 0) {
      return treeChats.map(c => ({
         id: c.id,
         targetId: c.id,
         label: clampRow(`${stripTofu(c.name)} (${c.count}) · ${stripTofu(c.age)}`, HOME_LIST_WIDTH - 24),
      }));
   }
   const hudChats = frame.hud?.chats ?? [];
   if (hudChats.length > 0) {
      return hudChats.map(c => ({
         id: c.id,
         targetId: c.id,
         label: clampRow(`${stripTofu(c.name)} (${c.count}) · ${stripTofu(c.age)}`, HOME_LIST_WIDTH - 24),
      }));
   }
   return [];
}

function buildQueueOrSessionListItems(frame: Frame, screen: 'queue' | 'sessions' | 'question'): FrameListItem[] {
   if (frame.protocol === 1 && !frame.listItems?.length) return [];
   if (frame.listItems && frame.listItems.length > 0) {
      return frame.listItems.map(item => ({
         ...item,
         label: clampRow(item.label, WIDTH - 24),
      }));
   }
   if (screen === 'sessions') {
      return visibleSessions(frame).map((s, idx) => {
         const rank = sessionRank(s);
         const badge = rank === 0 ? 'ЖДЁТ' : rank === 1 ? 'БЛОК' : 'РАБОТА';
         const title = stripTofu(s.title ?? s.name);
         const act = s.activity ? ` · ${stripTofu(s.activity)}` : '';
         const id = s.id ?? `session-${idx}`;
         return {
            id,
            targetId: id,
            label: clampRow(`${badge} · ${stripTofu(s.harness)} · ${title}${act}`, WIDTH - 24),
         };
      });
   }
   return frame.lines
      .map(l => stripTofu(l).replace(/^[›▸>]\s*/, ''))
      .filter(Boolean)
      .map((line, idx) => ({
         id: `${screen}-${idx}`,
         targetId: `${screen}-${idx}`,
         label: clampRow(line, WIDTH - 24),
      }));
}

function buildLearnListItems(frame: Frame): FrameListItem[] {
   // Never auto-fabricate listItems from frame.lines on screen === 'learn'.
   if (!frame.listItems || frame.listItems.length === 0) return [];
   return frame.listItems
      .map(item => ({
         ...item,
         label: clampRow(item.label, WIDTH - 24),
      }))
      .filter(item => item.label.length > 0);
}

function defaultFooter(screen: PluginScreen, frame: Frame): string {
   switch (screen) {
      case 'review': return 'Удерж.: «Устраивает» · 2×: Черновик';
      case 'dictation': return 'Отпустите для проверки · 2×: Отмена';
      case 'thread': return frame.hud?.thread?.canReply === false
         ? 'Только чтение · 2×: Назад'
         : 'Удерж.: Ответ · 2×: Назад';
      case 'delivery': return 'Только чтение · 2×: Назад';
      case 'call': return '1×: Перебить · 2×: Домой · Меню: Отбой';
      case 'question': return '1×: Ответить · 2×: Назад';
      case 'learn':
         if (frame.listItems && frame.listItems.length > 0) return '1×: Оценить · 2×: Назад';
         return frame.review ? '1×: Оценить · 2×: Назад' : '1×: Ответ · 2×: Назад';
      case 'sessions':
      case 'queue': return '1×: Открыть · 2×: Назад';
      default: return 'Свайп: выбор';
   }
}

function buildFullBodyLines(screen: PluginScreen, frame: Frame): string[] {
   if (frame.lines.length > 0) return frame.lines;
   if (screen === 'thread' && frame.hud?.thread) {
      return frame.hud.thread.messages.slice(-MAX_ROWS).map(m => `${m.sender}: ${m.text}`);
   }
   if ((screen === 'dictation' || screen === 'review') && frame.hud?.voice) {
      const text = stripTofu(frame.hud.voice.text);
      return text ? [text] : [screen === 'dictation' ? 'Говорите…' : 'Нет текста'];
   }
   if (screen === 'delivery' && frame.hud?.delivery) {
      return [frame.hud.delivery.app, frame.hud.delivery.text];
   }
   return [];
}

function buildFullTitle(screen: PluginScreen, frame: Frame): string {
   const raw = stripTofu(frame.title);
   if (raw && !/^TERN\s*·\s*HUD$/i.test(raw)) return raw;
   if (screen === 'thread' && frame.hud?.thread) {
      return `${stripTofu(frame.hud.thread.app)} · ${stripTofu(frame.hud.thread.chat)}`;
   }
   if (screen === 'dictation' && frame.hud?.voice) {
      return `Ответ для ${stripTofu(frame.hud.voice.chat)}`;
   }
   if (screen === 'review' && frame.hud?.voice) {
      return `Проверка · ${stripTofu(frame.hud.voice.chat)}`;
   }
   if (screen === 'delivery' && frame.hud?.delivery) {
      return stripTofu(frame.hud.delivery.app) || 'Доставка';
   }
   if (screen === 'call') return 'Carly';
   if (screen === 'learn') return 'Учёба';
   return raw || 'Tern';
}

function makeTextContainer(
   id: number,
   name: string,
   x: number,
   y: number,
   w: number,
   h: number,
   textColor: number,
   capture: boolean,
   content: string,
   border?: { width: number; color: number; radius: number; padding: number },
): ContainerSpec {
   return {
      id,
      name,
      x,
      y,
      w,
      h,
      textColor,
      capture,
      border: Boolean(border && border.width > 0),
      borderWidth: border?.width ?? 0,
      borderColor: border?.color ?? 0,
      borderRadius: border?.radius ?? 0,
      paddingLength: border?.padding ?? 0,
      content,
   };
}

export function layout(frame: Frame | null): PageLayout {
   const menuItems = resolveMenuItems(frame);
   const screen = resolveScreen(frame);

   if (!frame || screen === 'idle') {
      const hint = frame?.recoveryHint ? stripTofu(frame.recoveryHint) : '';
      if (hint) {
         return {
            topology: 'pulse',
            screen: 'idle',
            review: false,
            containers: [
               makeTextContainer(1, 'hdr', 16, 126, WIDTH, 42, 4, false, 'Tern'),
               makeTextContainer(2, 'body', 16, 176, WIDTH, 100, 3, true, clampRow(hint, WIDTH)),
            ],
            lists: [],
            images: [],
            menuItems,
         };
      }
      return {
         topology: 'blank',
         screen: 'idle',
         review: false,
         containers: [makeTextContainer(1, 'tern', 8, 126, 560, 140, 4, true, '')],
         lists: [],
         images: [],
         menuItems,
      };
   }

   if (screen === 'pulse') {
      const header = formatHeader(frame.title, frame.page, frame.pages, WIDTH);
      const body = formatLines(frame.lines, MAX_PULSE_ROWS, WIDTH);
      return {
         topology: 'pulse',
         screen: 'pulse',
         review: false,
         containers: [
            makeTextContainer(1, 'hdr', 16, 126, WIDTH, 42, 4, false, header),
            makeTextContainer(2, 'body', 16, 176, WIDTH, 100, 3, true, body),
         ],
         lists: [],
         images: [],
         menuItems,
      };
   }

   // Astra v3 §5 Home Action Center (exact 6 containers: 1 Image + 4 Text + 1 List)
   // and AyuGram split view (left Tern focus + right Native List of active chats).
   if (screen === 'home' || screen === 'ayugram') {
      const focus = resolveFocusCard(frame);
      const listItems = screen === 'home' ? buildHomeListItems(frame) : buildAyugramListItems(frame);
      // Never send an empty native list or invent actions the phone did not offer.
      if (listItems.length === 0) {
         return {
            topology: 'full',
            screen,
            review: false,
            containers: [
               makeTextContainer(1, 'hdr', 16, 24, WIDTH, 28, 3, false, frame.sectionTitle ?? (screen === 'home' ? 'Tern' : 'AyuGram')),
               makeTextContainer(2, 'body', 16, 80, WIDTH, 112, 4, true, screen === 'home' ? focus.header : 'Новых сообщений нет'),
               makeTextContainer(3, 'foot', 16, 232, WIDTH, 28, 2, false, '2×: Назад'),
            ],
            lists: [],
            images: [],
            menuItems,
         };
      }

      const rawStatus = stripTofu(focus.status);
      const brandRaw = /^Tern(?:\s*·|\s|$)/i.test(rawStatus)
         ? rawStatus
         : `Tern · ${rawStatus || 'тихо'}`;
      const brandText = clampRow(brandRaw, 176);
      const focusInnerW = FOCUS_CARD_WIDTH - FOCUS_CARD_INSET;
      const focusContent = [
         clampRow(focus.header, focusInnerW),
         clampRow(focus.detail, focusInnerW),
      ].join('\n');
      const hintText = clampRow(
         sanitizeHint(
            screen === 'ayugram' ? '1×: Открыть · 2×: Назад' : (focus.hint ?? frame.footer),
            screen === 'ayugram' ? '2×: Назад' : 'Свайп: выбор',
         ),
         FOCUS_CARD_WIDTH,
      );
      const rightHdr = clampRow(frame.sectionTitle ?? (screen === 'ayugram' ? 'AyuGram' : 'Входящие'), HOME_LIST_WIDTH);

      return {
         topology: screen,
         screen,
         review: false,
         images: [{
            id: 1,
            name: 'terminal',
            x: 16,
            y: 26,
            w: 24,
            h: 24,
            asset: 'terminal',
         }],
         containers: [
            makeTextContainer(2, 'brand', 52, 24, 176, 28, 4, false, brandText),
            makeTextContainer(3, 'focus', 16, 76, FOCUS_CARD_WIDTH, 72, 4, false, focusContent, {
               width: 1,
               color: 7,
               radius: 7,
               padding: 7,
            }),
            makeTextContainer(4, 'hint', 16, 212, FOCUS_CARD_WIDTH, 28, 2, false, hintText),
            makeTextContainer(5, 'inbox_hdr', 264, 24, HOME_LIST_WIDTH, 28, 3, false, rightHdr),
         ],
         lists: [{
            id: 6,
            name: 'inbox',
            x: 264,
            y: 76,
            w: HOME_LIST_WIDTH,
            h: 168,
            capture: true,
            selectBorder: true,
            itemWidth: HOME_LIST_WIDTH - 8,
            items: listItems,
         }],
         menuItems,
      };
   }

   // First-class Learn screen:
   // - Non-empty listItems => Grade / Multiple-Choice state (topology: 'question', prompt <= 2 lines + native ListContainer)
   // - Empty / omitted listItems => falls through to Card / Reveal state (topology: 'full', review: Boolean(frame.review)),
   //   NEVER auto-fabricating listItems from frame.lines.
   if (screen === 'learn') {
      const choices = buildLearnListItems(frame);
      if (choices.length > 0) {
         const header = formatHeader(buildFullTitle('learn', frame), frame.page, frame.pages, WIDTH);
         const promptText = formatLines(frame.lines, 2, WIDTH);
         const footer = clampRow(sanitizeHint(frame.footer, defaultFooter('learn', frame)), WIDTH);
         return {
            topology: 'question',
            screen: 'learn',
            review: false,
            images: [],
            containers: [
               makeTextContainer(1, 'hdr', 16, 24, WIDTH, 28, 3, false, header),
               makeTextContainer(2, 'prompt', 16, 60, WIDTH, 60, 4, false, promptText),
               makeTextContainer(4, 'foot', 16, 232, WIDTH, 28, 2, false, footer),
            ],
            lists: [{
               id: 3,
               name: 'options',
               x: 16,
               y: 128,
               w: WIDTH,
               h: 96,
               capture: true,
               selectBorder: true,
               itemWidth: WIDTH - 8,
               items: choices,
            }],
            menuItems,
         };
      }
   }

   // Native ListContainer screens: Question (prompt + options list), Queue (Запросы Tern), Sessions (Сессии).
   if (screen === 'question' && !frame.review) {
      const options = buildQueueOrSessionListItems(frame, 'question');
      if (options.length > 0) {
         const header = formatHeader(frame.title || 'Вопрос', frame.page, frame.pages, WIDTH);
         const promptText = formatLines(frame.lines, 2, WIDTH);
         const footer = clampRow(sanitizeHint(frame.footer, defaultFooter('question', frame)), WIDTH);
         return {
            topology: 'question',
            screen: 'question',
            review: false,
            images: [],
            containers: [
               makeTextContainer(1, 'hdr', 16, 24, WIDTH, 28, 3, false, header),
               makeTextContainer(2, 'prompt', 16, 60, WIDTH, 60, 4, false, promptText),
               makeTextContainer(4, 'foot', 16, 232, WIDTH, 28, 2, false, footer),
            ],
            lists: [{
               id: 3,
               name: 'options',
               x: 16,
               y: 128,
               w: WIDTH,
               h: 96,
               capture: true,
               selectBorder: true,
               itemWidth: WIDTH - 8,
               items: options,
            }],
            menuItems,
         };
      }
   }

   if (screen === 'queue' || screen === 'sessions') {
      const items = buildQueueOrSessionListItems(frame, screen);
      if (items.length > 0) {
         const title = frame.title || (screen === 'queue' ? 'Запросы Tern' : 'Сессии');
         const header = formatHeader(title, frame.page, frame.pages, WIDTH);
         const footer = clampRow(sanitizeHint(frame.footer, defaultFooter(screen, frame)), WIDTH);
         return {
            topology: 'list',
            screen,
            review: false,
            images: [],
            containers: [
               makeTextContainer(1, 'hdr', 16, 24, WIDTH, 28, 3, false, header),
               makeTextContainer(3, 'foot', 16, 232, WIDTH, 28, 2, false, footer),
            ],
            lists: [{
               id: 2,
               name: 'list',
               x: 16,
               y: 68,
               w: WIDTH,
               h: 152,
               capture: true,
               selectBorder: true,
               itemWidth: WIDTH - 8,
               items,
            }],
            menuItems,
         };
      }
   }

   // Full-width 576x288 layouts (left panel REMOVED): Thread, Dictation, Review, Delivery, Carly Call, empty fallback.
   const review = screen === 'review' || frame.review === true;
   const header = formatHeader(buildFullTitle(screen, frame), frame.page, frame.pages, WIDTH);
   const bodyWidth = review ? WIDTH - REVIEW_INSET : WIDTH;
   const bodyLines = buildFullBodyLines(screen, frame);
   const body = formatLines(bodyLines, MAX_ROWS, bodyWidth);
   const footerText = clampRow(sanitizeHint(frame.footer, defaultFooter(screen, frame)), WIDTH);

   return {
      topology: 'full',
      screen,
      review,
      images: [],
      lists: [],
      containers: [
         makeTextContainer(1, 'hdr', 16, 24, WIDTH, 28, 3, false, header),
         makeTextContainer(
            2,
            'body',
            16,
            80,
            WIDTH,
            112,
            4,
            true,
            body,
            review ? { width: 2, color: 12, radius: 8, padding: 12 } : undefined,
         ),
         makeTextContainer(3, 'foot', 16, 232, WIDTH, 28, review ? 3 : 2, false, footerText),
      ],
      menuItems,
   };
}

export type MirrorState = {
   active: boolean;
   mode: Mode;
   screen: PluginScreen;
   topology: Topology;
   review: boolean;
   dual: boolean;
   header: string;
   left: string;
   right: string;
   footer: string;
   showFooter: boolean;
   listItems: string[];
};

export function mirrorState(frame: Frame | null): MirrorState {
   const spec = layout(frame);
   if (!frame || spec.topology === 'blank') {
      return {
         active: false,
         mode: 'idle',
         screen: 'idle',
         topology: 'blank',
         review: false,
         dual: false,
         header: '',
         left: '',
         right: '',
         footer: '',
         showFooter: false,
         listItems: [],
      };
   }
   const byName = new Map(spec.containers.map(c => [c.name, c.content]));
   const listItems = spec.lists[0]?.items.map(i => i.label) ?? [];
   const dual = spec.topology === 'home' || spec.topology === 'ayugram';
   if (dual) {
      return {
         active: true,
         mode: frame.mode,
         screen: spec.screen,
         topology: spec.topology,
         review: false,
         dual: true,
         header: byName.get('brand') ?? '',
         left: byName.get('focus') ?? '',
         right: listItems.join('\n'),
         footer: byName.get('hint') ?? '',
         showFooter: true,
         listItems,
      };
   }
   return {
      active: true,
      mode: frame.mode,
      screen: spec.screen,
      topology: spec.topology,
      review: spec.review,
      dual: false,
      header: byName.get('hdr') ?? '',
      left: byName.get('body') ?? byName.get('prompt') ?? listItems.join('\n'),
      right: '',
      footer: byName.get('foot') ?? '',
      showFooter: spec.topology !== 'pulse',
      listItems,
   };
}

export type CanvasMirrorElements = {
   screen: { dataset: Record<string, string | undefined> };
   canvas: {
      hidden: boolean | string;
      getContext(type: '2d'): HudCanvas2D | null;
   };
   empty: { hidden: boolean | string };
};

export function applyCanvasMirror(els: CanvasMirrorElements, frame: Frame | null): MirrorState {
   const state = mirrorState(frame);
   els.screen.dataset.mode = state.mode;
   els.screen.dataset.screen = state.screen;
   els.screen.dataset.topology = state.topology;
   els.screen.dataset.review = state.review ? 'true' : 'false';
   els.screen.dataset.hud = frame?.hud?.kind ?? '';
   els.empty.hidden = state.active;
   els.canvas.hidden = !state.active;
   const ctx = els.canvas.getContext('2d');
   if (ctx) renderHudFrame(ctx, state.active ? frame : null);
   return state;
}

export type MirrorElements = {
   screen: { dataset: Record<string, string | undefined> };
   hdr: { hidden: boolean | string; textContent: string | null };
   body: { hidden: boolean | string };
   left: { textContent: string | null };
   right: { hidden: boolean | string; textContent: string | null };
   foot: { hidden: boolean | string; textContent: string | null };
   empty: { hidden: boolean | string };
};

export function applyMirror(els: MirrorElements, frame: Frame | null): MirrorState {
   const state = mirrorState(frame);
   els.screen.dataset.mode = state.mode;
   els.screen.dataset.screen = state.screen;
   els.screen.dataset.topology = state.topology;
   els.screen.dataset.review = state.review ? 'true' : 'false';
   els.empty.hidden = state.active;
   els.hdr.hidden = !state.active;
   els.body.hidden = !state.active;
   els.foot.hidden = !state.showFooter;
   if (!state.active) {
      els.hdr.textContent = '';
      els.left.textContent = '';
      els.right.hidden = true;
      els.right.textContent = '';
      els.foot.textContent = '';
      return state;
   }
   els.hdr.textContent = state.header;
   els.left.textContent = state.left;
   els.right.hidden = !state.dual;
   els.right.textContent = state.right;
   els.foot.textContent = state.footer;
   return state;
}

type ActiveHold = {
   holdId: string;
   source: InputSource;
   targetId: string | null;
   startedAt: number;
   pttStarted: boolean;
   rev: number;
   interactionEpoch?: number;
   session?: string;
};

type PendingHoldEnd = {
   holdId: string | null;
   source: InputSource;
   index: number | null;
   targetId: string | null;
   rev?: number;
   interactionEpoch?: number;
   session?: string;
};

type PendingCancelBack = {
   source: InputSource;
   rev: number;
   targetId: string | null;
   interactionEpoch?: number;
   session?: string;
};

export type LensOptions = {
   trace?: TraceRingBuffer;
   ptt?: G2PttController;
   bridgeReady?: boolean;
};

export class Lens {
   private glassesSn = '';
   private ringSn = '';
   private sample = 0;
   private firstEvent: Device | null = null;
   private bridgeAckAt = -Infinity;
   private wear: Wear = 'unknown';
   private battery: number | null = null;
   private ring = false;
   private sampledAt = -Infinity;
   private confirmedAt = -Infinity;

   // Explicit M0.1 split state machine flags.
   private pageMounted = false;
   private osOverlayOpen = false;
   private appBackground = false;
   private bridgeReady = true;
   private starting = false;

   private launchSource: LaunchSource | null = null;
   private launchPending = false;
   private link: Link | null = null;
   private epoch = 0;
   private request = 0;
   private highest = -1;
   private lastSession: string | null = null;
   private shown: Frame | null = null;
   private shownLayout: PageLayout | null = null;
   private pendingFrame: Frame | null = null;
   private writing = false;
   private clearing = false;
   private acting = false;

   private cmdSeq = 0;
   private readonly outstanding = new Map<string, {
      session: string; action: Gesture; source: InputSource; rev: number; since: number; polling: boolean;
   }>();
   private holdSeq = 0;
   private activeHold: ActiveHold | null = null;
   private pendingHoldEnd: PendingHoldEnd | null = null;
   private pendingCancelBack: PendingCancelBack | null = null;
   private holdWatchdog: ReturnType<typeof setTimeout> | null = null;

   private pollListener: ((ms: number) => void) | null = null;
   private lastPollMs = IDLE_POLL_MS;
   private readonly trace?: TraceRingBuffer;
   private readonly ptt?: G2PttController;

   constructor(
      private page: Page,
      private expired: () => void,
      private report: (status: Status, fresh: boolean, frame: Frame | null, connected: boolean) => void,
      private now = Date.now,
      options: LensOptions = {},
   ) {
      if (options.trace) this.trace = options.trace;
      if (options.ptt) this.ptt = options.ptt;
      if (options.bridgeReady !== undefined) this.bridgeReady = options.bridgeReady;
   }

   stateFlags(): TraceStateFlags {
      return {
         mounted: this.pageMounted,
         overlay: this.osOverlayOpen,
         bg: this.appBackground,
         worn: this.wear === 'worn',
         bridgeReady: this.bridgeReady,
         writing: this.writing,
         acting: this.acting,
      };
   }

   setBridgeReady(ready: boolean) {
      this.bridgeReady = ready;
      this.recordLifecycle('bridge_ready', ready ? 'ready' : 'not_ready');
      this.update();
   }

   setLaunchSource(source: LaunchSource) {
      this.launchSource = source;
      this.launchPending = true;
      this.recordLifecycle('launch_source', source);
      if (this.link && !this.appBackground) {
         void this.poll();
      }
   }

   getLaunchSource(): LaunchSource | null {
      return this.launchSource;
   }

   activeScreen(): PluginScreen {
      return resolveScreen(this.shown);
   }

   activeLayout(): PageLayout {
      return this.shownLayout ?? layout(this.shown);
   }

   isCaptureContainer(cid?: number | null, name?: string | null): boolean {
      const current = this.activeLayout();
      if (current.topology === 'blank') {
         const idOk = cid == null || cid === 1;
         const nameOk = !name || name === 'tern';
         return idOk && nameOk;
      }
      for (const c of current.containers) {
         if (!c.capture) continue;
         const idMatch = cid == null || c.id === cid;
         const nameMatch = !name || c.name === name;
         if (idMatch && nameMatch) return true;
      }
      for (const l of current.lists) {
         if (!l.capture) continue;
         const idMatch = cid == null || l.id === cid;
         const nameMatch = !name || l.name === name;
         if (idMatch && nameMatch) return true;
      }
      return false;
   }

   private recordLifecycle(eventType: string, resultStatus: string | null = null, dropReason: string | null = null) {
      this.trace?.record({
         rawEnvelope: 'lifecycle',
         eventType,
         source: 'system',
         stateFlags: this.stateFlags(),
         screen: this.shown ? resolveScreen(this.shown) : 'idle',
         focusId: this.shown?.focusId ?? null,
         rev: this.shown?.revision ?? null,
         epoch: this.shown?.interactionEpoch ?? null,
         dropReason,
         resultStatus,
      });
   }

   private pttContext(): PttContext {
      return {
         worn: this.wear === 'worn',
         osOverlayOpen: this.osOverlayOpen,
         appBackground: this.appBackground,
         carlyCallActive: isCallActive(this.shown),
         audioPolicy: this.shown?.audioPolicy,
         screen: this.shown ? resolveScreen(this.shown) : 'idle',
         rev: this.shown?.revision ?? null,
         epoch: this.shown?.interactionEpoch ?? null,
         stateFlags: this.stateFlags(),
         link: this.link,
      };
   }

   handleAudioEvent(audio: AudioEventPayload): void {
      if (!this.ptt) {
         audio.audioPcm.fill(0);
         return;
      }
      this.ptt.handleAudioEvent(audio, () => this.pttContext());
   }

   pollIntervalMs(): number {
      if (canProject(this.wear) || this.shown !== null || this.clearing) return ACTIVE_POLL_MS;
      if (this.link !== null && this.sampledAt === -Infinity) return ACTIVE_POLL_MS;
      return IDLE_POLL_MS;
   }

   onPollIntervalChange(listener: ((ms: number) => void) | null) {
      this.pollListener = listener;
      this.lastPollMs = this.pollIntervalMs();
   }

   private syncPollInterval() {
      const next = this.pollIntervalMs();
      if (next !== this.lastPollMs) {
         this.lastPollMs = next;
         this.pollListener?.(next);
      }
   }

   connect(link: Link) {
      this.outstanding.clear();
      this.pendingHoldEnd = null;
      this.pendingCancelBack = null;
      this.link = link;
      this.bridgeAckAt = -Infinity;
      this.highest = -1;
      this.lastSession = null;
      this.pendingFrame = null;
      this.syncPollInterval();
      this.tick();
   }

   disconnect() {
      this.cancelActiveHold('disconnect');
      this.outstanding.clear();
      this.pendingHoldEnd = null;
      this.pendingCancelBack = null;
      this.sample++;
      this.firstEvent = null;
      this.bridgeAckAt = -Infinity;
      this.link = null;
      this.highest = -1;
      this.lastSession = null;
      this.pendingFrame = null;
      this.sampledAt = -Infinity;
      this.invalidate();
   }

   noteRing(sn?: string) {
      if (sn) this.ringSn = sn;
      if (!this.ring) {
         this.ring = true;
         this.update();
      }
   }

   private status(): Status {
      const ready = this.bridgeReady && this.pageMounted && canProject(this.wear) &&
         !this.appBackground && !this.clearing && this.now() - this.sampledAt < FRESH;
      const base: Status = {
         wear: this.appBackground ? 'background' : this.wear,
         ready,
         seen: ready ? this.shown?.revision ?? 0 : 0,
         battery: this.battery,
         ring: this.ring,
      };
      if (this.launchSource !== null) base.launchSource = this.launchSource;
      if (this.osOverlayOpen) base.osOverlayOpen = true;
      return base;
   }

   private update() {
      this.syncPollInterval();
      const now = this.now();
      const connected = this.link !== null && !this.appBackground &&
         now - this.bridgeAckAt < this.pollIntervalMs() + FRESH;
      this.report(this.status(), now - this.confirmedAt < FRESH, this.shown, connected);
   }

   private clearHoldWatchdog() {
      if (this.holdWatchdog !== null) {
         clearTimeout(this.holdWatchdog);
         this.holdWatchdog = null;
      }
   }

   private cancelActiveHold(reason: string) {
      this.clearHoldWatchdog();
      const active = this.activeHold;
      this.activeHold = null;
      this.pendingHoldEnd = null;
      this.pendingCancelBack = null;
      if (this.ptt?.isActive()) {
         void this.ptt.cancel(this.pttContext(), reason);
      }
      if (active && this.link) {
         const link = this.link;
         const current = this.shown;
         const rev = current?.revision ?? active.rev;
         const started = this.now();
         const commandId = `cmd-${++this.cmdSeq}-${started}`;
         const meta: GestureMeta = {
            commandId,
            holdId: active.holdId,
         };
         const interactionEpoch = current?.interactionEpoch ?? active.interactionEpoch;
         if (interactionEpoch !== undefined) meta.interactionEpoch = interactionEpoch;
         const session = current?.commands?.session ?? active.session ?? this.lastSession;
         if (session && interactionEpoch !== undefined) meta.session = session;
         if (active.targetId !== null) meta.targetId = active.targetId;
         if (meta.session && link.receipt && this.outstanding.size < 16) {
            this.outstanding.set(commandId, {
               session: meta.session,
               action: 'hold_end',
               source: active.source,
               rev,
               since: started,
               polling: true,
            });
         }
         this.trace?.record({
            rawEnvelope: 'gesture',
            eventType: 'hold_end',
            source: active.source,
            stateFlags: this.stateFlags(),
            commandId,
            screen: current ? resolveScreen(current) : 'idle',
            rev,
            dropReason: reason,
            resultStatus: 'cancelled',
         });
         void link.gesture(rev, 'hold_end', active.source, null, meta)
            .then(res => {
               if (link !== this.link || (res?.status !== 'received' && res?.status !== 'executing')) {
                  this.outstanding.delete(commandId);
               }
            })
            .catch(error => {
               this.denied(link, error);
            })
            .finally(() => {
               const pending = this.outstanding.get(commandId);
               if (pending) pending.polling = false;
            });
      }
   }

   // SDK writes are serial. A privacy clear outranks any pending redraw and is retried on failure.
   private invalidate() {
      this.epoch++;
      this.confirmedAt = -Infinity;
      this.pendingFrame = null;
      if (this.shown || this.writing) this.clearing = true;
      this.shown = null;
      this.shownLayout = null;
      this.clear();
      this.update();
   }

   private clear() {
      if (!this.clearing || this.writing) return;
      this.writing = true;
      void this.page.show(null).catch(() => false).then(ok => {
         this.writing = false;
         this.clearing = !ok;
         this.update();
         this.flushPendingHoldEnd();
      });
   }

   /**
    * Even Contextual Menu lifecycle (SDK 0.0.16):
    * - FOREGROUND_ENTER_EVENT => osOverlayOpen = true (DO NOT clear page or stop polling!)
    * - FOREGROUND_EXIT_EVENT  => osOverlayOpen = false + immediate active frame refresh!
    */
   overlay(open: boolean) {
      if (this.osOverlayOpen === open) return;
      this.osOverlayOpen = open;
      this.recordLifecycle(open ? 'foreground_enter_overlay' : 'foreground_exit_overlay', open ? 'overlay_open' : 'overlay_closed');
      if (open) {
         if (this.ptt?.isActive()) {
            void this.ptt.cancel(this.pttContext(), 'os_overlay_open');
         }
         this.update();
         return;
      }
      // Returning from system overlay: immediately refresh active frame without tearing down page.
      this.update();
      if (!this.appBackground && this.link) {
         void this.poll();
      }
   }

   /**
    * App lifecycle (SYSTEM_EXIT_EVENT, ABNORMAL_EXIT_EVENT, pagehide, pageshow).
    */
   visible(active: boolean) {
      if (active === !this.appBackground) return;
      this.appBackground = !active;
      if (!active) {
         this.osOverlayOpen = false;
         this.cancelActiveHold('app_background');
      }
      this.sample++;
      this.wear = active ? 'unknown' : 'background';
      this.firstEvent = null;
      this.bridgeAckAt = -Infinity;
      if (active) this.sampledAt = -Infinity;
      this.recordLifecycle(active ? 'app_foreground' : 'app_background');
      this.invalidate();
      if (active) this.tick();
      else void this.poll(); // One final negative acknowledgement, never a background timer.
   }

   changed(device: Device) {
      if (device.kind === 'ring') {
         if (device.sn) this.ringSn = device.sn;
         const nextRing = device.wear !== 'disconnected';
         if (this.ring !== nextRing) {
            this.ring = nextRing;
            this.update();
         }
         return;
      }
      if (this.ringSn && device.sn && device.sn === this.ringSn) {
         const nextRing = device.wear !== 'disconnected';
         if (this.ring !== nextRing) {
            this.ring = nextRing;
            this.update();
         }
         return;
      }
      if (this.appBackground || !this.link || !device.sn) return;
      // A push can arrive while the first identity lookup is in flight.
      // Do not trust it until the G2 model and serial have been verified.
      if (!this.glassesSn) {
         this.firstEvent = device;
         return;
      }
      if (device.sn !== this.glassesSn) return;
      const waking = !canProject(this.wear) && canProject(device.wear);
      this.sample++; // A verified G2 callback wins over every older getDeviceInfo.
      this.battery = device.wear === 'disconnected' ? null : (device.battery ?? this.battery);
      this.observe(device.wear);
      if (waking && this.pageMounted) void this.poll();
   }

   private ensureStarted() {
      if (this.pageMounted || this.starting || !this.link || this.appBackground || !this.bridgeReady) {
         return;
      }
      this.starting = true;
      // Register the container before accepting any frame from the phone.
      void this.page.start(null).catch(() => false).then(ok => {
         this.starting = false;
         this.pageMounted = ok;
         this.recordLifecycle('page_start', ok ? 'mounted' : 'failed');
         this.update();
         if (ok && !this.appBackground && this.link) {
            void this.poll();
         }
      });
   }

   private observe(wear: Wear) {
      const lost = canProject(this.wear) && (!canProject(wear) || this.now() - this.sampledAt >= FRESH);
      const removed = this.wear === 'worn' && wear !== 'worn';
      this.wear = wear;
      this.sampledAt = this.now();
      if (lost || removed) this.cancelActiveHold('wear_lost');
      if (lost) this.invalidate();
      if (canProject(wear)) this.ensureStarted();
      this.update();
   }

   private checkFreshness() {
      if (canProject(this.wear) && this.now() - this.sampledAt >= FRESH) this.observe('unknown');
      else if (this.confirmedAt !== -Infinity && this.now() - this.confirmedAt >= FRESH) this.invalidate();
   }

   tick() {
      if (this.appBackground) return;
      this.clear();
      if (!this.link) return;
      this.checkFreshness();
      const id = ++this.sample;
      const before = this.now();
      this.firstEvent = null;
      void this.page.snapshot().catch(() => null).then(device => {
         if (id !== this.sample || this.now() - before >= FRESH) return;
         // M0.1: DeviceModel.Ring1 snapshots MUST NEVER wipe glasses serial, battery, or wear!
         if (device?.kind === 'ring') {
            if (device.sn) this.ringSn = device.sn;
            this.ring = device.wear !== 'disconnected';
            this.update();
            return;
         }
         if (this.glassesSn && this.glassesSn !== device?.sn) this.invalidate();
         this.glassesSn = device?.sn ?? '';
         const pushed = this.firstEvent;
         this.firstEvent = null;
         const sample = device?.kind === 'glasses' && pushed?.sn === device.sn &&
            canProject(device.wear) ? pushed : device;
         this.battery = !sample || sample.wear === 'disconnected' ? null : sample.battery;
         this.observe(sample?.wear ?? 'unknown');
      });
      void this.poll();
      this.pollReceipts(this.link);
      this.flushTrace();
   }

   // Query by original id only. A lost POST response never resubmits a command.
   private pollReceipts(link: Link) {
      if (!link.receipt) return;
      for (const [id, pending] of this.outstanding) {
         if (pending.polling) continue;
         pending.polling = true;
         const expired = this.now() - pending.since > 15000;
         const query: Promise<GestureResponse> = expired
            ? Promise.resolve({ ok: false, status: 'unknown' })
            : link.receipt(pending.session, id);
         void query.then(result => {
            if (link !== this.link || !this.outstanding.has(id)) return;
            if (result.status === 'received' || result.status === 'executing') return;
            this.outstanding.delete(id);
            this.recordGestureTrace(pending.action, pending.source, id, result, null, null, pending.rev);
         }).catch(error => this.denied(link, error)).finally(() => { pending.polling = false; });
      }
   }

   private flushTrace() {
      if (!this.trace || !this.link?.trace) return;
      const pending = this.trace.pendingFlush();
      if (pending.length > 0) {
         void this.link.trace(pending);
      }
   }

   private denied(link: Link, error: unknown) {
      if (link !== this.link || !(error instanceof HttpError) || error.status !== 401) return;
      this.cancelActiveHold('unauthorized');
      this.link = null;
      this.invalidate();
      this.expired();
   }

   private async poll() {
      const link = this.link;
      if (!link) return;
      const id = ++this.request;
      const epoch = this.epoch;
      const status = this.status();
      const before = this.now();
      let frame: Frame;
      try {
         frame = await link.frame(status);
      } catch (error) {
         if (id !== this.request || epoch !== this.epoch || link !== this.link) return;
         this.bridgeAckAt = -Infinity;
         this.denied(link, error);
         this.update();
         return;
      }
      const ackMs = Math.max(0, this.now() - before);
      this.checkFreshness();
      if (id !== this.request || epoch !== this.epoch || link !== this.link || ackMs >= FRESH) return;
      const firstAck = this.now() - this.bridgeAckAt >= this.pollIntervalMs() + FRESH;
      this.bridgeAckAt = this.now();
      if (firstAck) this.update();
      if (frame.commands) {
         if (this.lastSession !== null && frame.commands.session !== this.lastSession) {
            this.highest = -1;
            this.lastSession = frame.commands.session;
            if (this.shown || this.writing) {
               this.invalidate();
               return;
            }
         } else {
            this.lastSession = frame.commands.session;
         }
      }
      const isRecoveryFrame = frame.revision === 0 && Boolean(frame.recoveryHint);
      if (!status.ready || !this.status().ready || (!isRecoveryFrame && frame.revision < this.highest)) {
         return;
      }
      if (!isRecoveryFrame) {
         this.highest = frame.revision;
      }
      this.confirmedAt = before;
      if (this.shown?.revision === frame.revision && this.shown?.recoveryHint === frame.recoveryHint) return;
      if (this.writing) {
         // Coalesce newer frames while an image/text write is in flight so we never
         // wipe the glasses screen mid-draw.
         if (!this.pendingFrame || frame.revision > this.pendingFrame.revision) {
            this.pendingFrame = frame;
         }
         return;
      }
      await this.present(frame, epoch, ackMs);
   }

   private applyLaunchRouting(frame: Frame): Frame {
      if (!this.launchPending) return frame;
      this.launchPending = false;
      // On launch via onLaunchSource, an active Carly call opens Carly Call directly; otherwise Home.
      if (frame.audioPolicy?.carlyCallActive === true && frame.screen === undefined && frame.mode === 'dashboard') {
         return { ...frame, mode: 'call', screen: 'call' };
      }
      return frame;
   }

   private async present(rawFrame: Frame, epoch: number, ackMs: number | null = null) {
      const frame = this.applyLaunchRouting(rawFrame);
      this.writing = true;
      const renderStart = this.now();
      const ok = await this.page.show(frame).catch(() => false);
      const lensMs = Math.max(0, this.now() - renderStart);
      this.writing = false;
      this.checkFreshness();
      if (ok === 'deferred' && epoch === this.epoch && this.status().ready) {
         // The phone retains the latest snapshot. A fresh poll retries even the
         // same revision because neither shown nor the render receipt advanced.
         this.pendingFrame = null;
         this.flushPendingHoldEnd();
         return;
      }
      if (!ok || epoch !== this.epoch || !this.status().ready) {
         this.clearing = true;
         this.invalidate();
         this.flushPendingHoldEnd();
         return;
      }
      this.shown = frame;
      this.shownLayout = layout(frame);
      this.trace?.record({
         rawEnvelope: 'frame',
         eventType: 'present',
         source: 'system',
         stateFlags: this.stateFlags(),
         screen: this.shownLayout.screen,
         focusId: frame.focusId ?? null,
         rev: frame.revision,
         epoch: frame.interactionEpoch ?? null,
         resultStatus: 'applied',
         ackMs,
         lensMs,
      });
      this.update();
      this.flushPendingHoldEnd();
      if (frame.commands && frame.review) void this.poll();
      const next = this.pendingFrame;
      this.pendingFrame = null;
      if (next && next.revision > frame.revision && epoch === this.epoch && this.status().ready) {
         void this.present(next, epoch, null);
      }
   }

   private flushPendingHoldEnd() {
      if (this.acting) return;
      const cancel = this.pendingCancelBack;
      if (cancel) {
         this.pendingCancelBack = null;
         void this.dispatchCancelBack(cancel);
         return;
      }
      const release = this.pendingHoldEnd;
      if (!release) return;
      this.pendingHoldEnd = null;
      void this.dispatchHoldEnd(release);
   }

   private async dispatchCancelBack(cancel: PendingCancelBack) {
      const link = this.link;
      if (!link || this.appBackground) return;
      const current = this.shown;
      const rev = current?.revision ?? cancel.rev;
      const commandId = `cmd-${++this.cmdSeq}-${this.now()}`;
      const meta: GestureMeta = { commandId };
      const interactionEpoch = current?.interactionEpoch ?? cancel.interactionEpoch;
      if (interactionEpoch !== undefined) meta.interactionEpoch = interactionEpoch;
      const session = current?.commands?.session ?? cancel.session;
      if (session && interactionEpoch !== undefined) meta.session = session;
      const targetId = current?.focusId ?? cancel.targetId;
      if (targetId !== null) meta.targetId = targetId;

      this.acting = true;
      const started = this.now();
      try {
         if (meta.session && link.receipt && this.outstanding.size < 16) {
            this.outstanding.set(commandId, {
               session: meta.session, action: 'back', source: cancel.source, rev, since: started, polling: true,
            });
         }
         const res = await link.gesture(rev, 'back', cancel.source, null, meta);
         const ackMs = Math.max(0, this.now() - started);
         this.recordGestureTrace('back', cancel.source, commandId, res, ackMs, null, rev);
         if (res?.status !== 'received' && res?.status !== 'executing') this.outstanding.delete(commandId);
         if (link === this.link && !this.appBackground) {
            if (res?.status === 'stale') {
               this.tick();
            } else {
               void this.poll();
            }
         }
      } catch (error) {
         this.denied(link, error);
         if (link === this.link && error instanceof HttpError && error.status === 409 && !this.appBackground) {
            this.tick();
         }
      } finally {
         const pending = this.outstanding.get(commandId);
         if (pending) pending.polling = false;
         this.acting = false;
         this.flushPendingHoldEnd();
      }
   }

   private async dispatchHoldEnd(release: PendingHoldEnd) {
      const link = this.link;
      if (!link || this.appBackground) return;
      const current = this.shown;
      const rev = current?.revision ?? release.rev ?? 0;
      const commandId = `cmd-${++this.cmdSeq}-${this.now()}`;
      const meta: GestureMeta = {
         commandId,
         holdId: release.holdId,
      };
      const interactionEpoch = current?.interactionEpoch ?? release.interactionEpoch;
      if (interactionEpoch !== undefined) meta.interactionEpoch = interactionEpoch;
      const session = current?.commands?.session ?? release.session;
      if (session && interactionEpoch !== undefined) meta.session = session;
      if (release.targetId !== null) meta.targetId = release.targetId;

      this.acting = true;
      const started = this.now();
      try {
         if (meta.session && link.receipt && this.outstanding.size < 16) {
            this.outstanding.set(commandId, {
               session: meta.session, action: 'hold_end', source: release.source, rev, since: started, polling: true,
            });
         }
         const res = await link.gesture(rev, 'hold_end', release.source, release.index, meta);
         const ackMs = Math.max(0, this.now() - started);
         this.recordGestureTrace('hold_end', release.source, commandId, res, ackMs, null, rev);
         if (res?.status !== 'received' && res?.status !== 'executing') this.outstanding.delete(commandId);
         if (link === this.link && !this.appBackground) {
            void this.poll();
         }
      } catch (error) {
         this.denied(link, error);
         if (link === this.link && error instanceof HttpError && error.status === 409 && !this.appBackground) {
            this.tick();
         }
      } finally {
         const pending = this.outstanding.get(commandId);
         if (pending) pending.polling = false;
         this.acting = false;
         this.flushPendingHoldEnd();
      }
   }

   private recordGestureTrace(
      gesture: Gesture,
      source: InputSource,
      commandId: string,
      response: GestureResponse | void,
      ackMs: number | null,
      dropReason: string | null,
      rev = this.shown?.revision ?? null,
   ) {
      const status = response?.status ?? 'unknown';
      this.trace?.record({
         rawEnvelope: 'gesture',
         eventType: gesture,
         source,
         stateFlags: this.stateFlags(),
         commandId,
         screen: this.shown ? resolveScreen(this.shown) : 'idle',
         focusId: this.shown?.focusId ?? null,
         rev,
         epoch: this.shown?.interactionEpoch ?? null,
         dropReason,
         resultStatus: dropReason ? 'dropped' : status,
         ackMs,
      });
   }

   private resolveTargetId(action: LensAction, index: number | null): string | null {
      const current = this.shown;
      if (!current) return null;
      if (action === 'select' && index !== null) {
         const list = this.activeLayout().lists[0];
         const item = list?.items[index];
         if (item) return item.targetId ?? item.id;
      }
      return current.focusId ?? null;
   }

   async input(action: LensAction, source: InputSource = 'unknown', index: number | null = null) {
      if (source === 'ring') this.noteRing();
      this.checkFreshness();
      const link = this.link;
      const current = this.shown;
      const screen = resolveScreen(current);
      const atRoot = !current || screen === 'home' || screen === 'idle';
      const gesture: Gesture = action === 'double' ? (atRoot ? 'exit' : 'back') : action;

      // M0.1 + M3.1: Protect hold_end across BOTH writing === true AND acting === true,
      // independent of revision/interactionEpoch!
      if (action === 'hold_end') {
         this.clearHoldWatchdog();
         const active = this.activeHold;
         this.activeHold = null;
         if (this.ptt?.isActive()) {
            void this.ptt.stop(this.pttContext(), 'hold_end');
         }
         if (!active && this.pendingCancelBack) return;
         const release: PendingHoldEnd = {
            holdId: active?.holdId ?? null,
            source,
            index,
            targetId: active?.targetId ?? this.resolveTargetId(action, index),
            ...(active ? { rev: active.rev } : {}),
            ...(active?.interactionEpoch !== undefined ? { interactionEpoch: active.interactionEpoch } : {}),
            ...(active?.session ? { session: active.session } : {}),
         };
         if (!link || this.appBackground || (!current && !active)) {
            this.recordGestureTrace('hold_end', source, `cmd-${++this.cmdSeq}`, undefined, null, 'not_ready');
            return;
         }
         if (this.acting) {
            this.pendingHoldEnd = release;
            return;
         }
         await this.dispatchHoldEnd(release);
         return;
      }

      if (action === 'double' && (this.activeHold || this.ptt?.isActive())) {
         const isTelegramHold = current?.mode === 'telegram' &&
            (screen === 'thread' || screen === 'review' || screen === 'dictation');
         if (!isTelegramHold || !link || !current || !this.status().ready) {
            this.cancelActiveHold('user_cancel');
            return;
         }
         // Active Telegram dictation/confirm hold: NEVER send hold_end (which runs TgReplyFinish).
         // Close local G2 mic immediately, clear activeHold, and dispatch 'back' directly
         // (or defer until in-flight acting completes so it lands after hold_start).
         this.clearHoldWatchdog();
         this.activeHold = null;
         this.pendingHoldEnd = null;
         if (this.ptt?.isActive()) {
            void this.ptt.cancel(this.pttContext(), 'user_cancel');
         }
         const cancel: PendingCancelBack = {
            source,
            rev: current.revision,
            targetId: this.resolveTargetId('double', index),
            ...(current.interactionEpoch !== undefined ? { interactionEpoch: current.interactionEpoch } : {}),
            ...(current.commands ? { session: current.commands.session } : {}),
         };
         if (this.acting) {
            this.pendingCancelBack = cancel;
            return;
         }
         await this.dispatchCancelBack(cancel);
         return;
      }

      if (gesture === 'exit' && !this.appBackground) this.page.exit();
      if (!link || !current || this.writing || !this.status().ready) {
         const reason = !link ? 'no_link' : !current ? 'no_frame' : this.writing ? 'writing' : 'not_ready';
         this.recordGestureTrace(gesture, source, `cmd-${++this.cmdSeq}`, undefined, null, reason);
         return;
      }
      if (this.acting) {
         this.recordGestureTrace(gesture, source, `cmd-${++this.cmdSeq}`, undefined, null, 'acting_busy');
         return;
      }

      const commandId = `cmd-${++this.cmdSeq}-${this.now()}`;
      const targetId = this.resolveTargetId(action, index);
      const meta: GestureMeta = { commandId };
      if (current.commands) meta.session = current.commands.session;
      if (current.interactionEpoch !== undefined) meta.interactionEpoch = current.interactionEpoch;
      if (targetId !== null) meta.targetId = targetId;
      if (action === 'menu' && index !== null) {
         meta.menuItemId = index;
      } else if (index !== null && this.activeLayout().lists.length > 0) {
         meta.listIndex = index;
      }

      if (action === 'hold_start') {
         const pttStarted = Boolean(this.ptt && this.ptt.canStart(this.pttContext()).ok);
         const holdId = `${pttStarted ? 'ptt' : 'h'}-${++this.holdSeq}-${this.now()}`;
         meta.holdId = holdId;
         this.activeHold = {
            holdId,
            source,
            targetId,
            startedAt: this.now(),
            pttStarted,
            rev: current.revision,
            ...(current.interactionEpoch !== undefined ? { interactionEpoch: current.interactionEpoch } : {}),
            ...(current.commands ? { session: current.commands.session } : {}),
         };
         this.clearHoldWatchdog();
         this.holdWatchdog = setTimeout(() => {
            this.holdWatchdog = null;
            if (this.activeHold?.holdId === holdId) {
               this.cancelActiveHold('hold_watchdog');
            }
         }, HOLD_WATCHDOG_MS);
         if (pttStarted && this.ptt && !current.commands) {
            void this.ptt.start(holdId, () => this.pttContext());
         }
      }

      this.acting = true;
      const started = this.now();
      try {
         if (meta.session && link.receipt && this.outstanding.size < 16) {
            this.outstanding.set(commandId, {
               session: meta.session, action: gesture, source, rev: current.revision, since: started, polling: true,
            });
         }
         const response = await link.gesture(current.revision, gesture, source, index, meta);
         if (gesture === 'hold_start' && current.commands && meta.holdId?.startsWith('ptt-') && this.ptt &&
             response?.status === 'received') {
            const holdId = meta.holdId;
            if (this.activeHold?.holdId === holdId && link === this.link) {
               void this.ptt.start(holdId, () => this.pttContext()).then(opened => {
                  if (!opened) void link.audio?.(holdId, 'cancel').catch(() => false);
               });
            } else {
               void link.audio?.(holdId, 'cancel').catch(() => false);
            }
         }
         const ackMs = Math.max(0, this.now() - started);
         this.recordGestureTrace(gesture, source, commandId, response, ackMs, null, current.revision);
         if (response?.status !== 'received' && response?.status !== 'executing') this.outstanding.delete(commandId);

         if (link === this.link && !this.appBackground && gesture !== 'exit') {
            const status = response && typeof response === 'object' ? response.status : undefined;
            if (status === 'stale') {
               this.tick();
            } else {
               // Immediate refresh poll after /gesture (zero 1s ACTIVE_POLL_MS wait);
               // on status === 'unknown', never auto-retry the gesture — only safe status poll.
               void this.poll();
            }
         }
      } catch (error) {
         if (gesture === 'hold_start' && meta.holdId?.startsWith('ptt-') && current.commands) {
            void link.audio?.(meta.holdId, 'cancel').catch(() => false);
         }
         this.denied(link, error);
         if (link === this.link && error instanceof HttpError && error.status === 409 && !this.appBackground) {
            this.tick();
         }
      } finally {
         const pending = this.outstanding.get(commandId);
         if (pending) pending.polling = false;
         this.acting = false;
         this.flushPendingHoldEnd();
      }
   }
}
