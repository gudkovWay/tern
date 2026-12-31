import type { EvenAppBridge } from '@evenrealities/even_hub_sdk';

export type Wear = 'worn' | 'off' | 'case' | 'charging' | 'unknown' | 'disconnected' | 'background';
export type Mode = 'dashboard' | 'queue' | 'call' | 'telegram' | 'pulse' | 'idle';
export type Gesture = 'up' | 'down' | 'select' | 'back' | 'exit' | 'hold_start' | 'hold_end' | 'menu';
export type InputSource = 'glasses_r' | 'glasses_l' | 'ring' | 'unknown';

export type HudKind =
   | 'dashboard'
   | 'tree'
   | 'thread'
   | 'voice_dictate'
   | 'voice_review'
   | 'call'
   | 'queue';

export type HudSession = {
   harness: string;
   name: string;
   state: string;
   urgent: boolean;
};

export type HudChat = {
   id: string;
   name: string;
   count: number;
   age: string;
   preview: string;
};

export type HudDelivery = {
   app: string;
   text: string;
};

export type HudTreeApp = {
   id: string;
   label: string;
   sub: string;
   active: boolean;
};

export type HudTreeChat = {
   id: string;
   name: string;
   count: number;
   age: string;
   preview: string;
   selected: boolean;
};

export type HudTree = {
   level: string;
   apps: HudTreeApp[];
   chats: HudTreeChat[];
};

export type HudThreadMsg = {
   sender: string;
   time: string;
   text: string;
   latest: boolean;
};

export type HudThread = {
   app: string;
   chat: string;
   count: number;
   canReply: boolean;
   messages: HudThreadMsg[];
};

export type HudVoice = {
   chat: string;
   stage: string;
   elapsedSec: number;
   text: string;
};

export type HudData = {
   kind: HudKind;
   date: string;
   time: string;
   battery: number | null;
   unreadTotal: number;
   weekPct: number | null;
   limitsSub: string;
   usdtRub: string;
   ompCount: number;
   agyCount: number;
   waitingCount: number;
   rtt: string;
   online: boolean;
   sessions: HudSession[];
   chats: HudChat[];
   selectedChat: number;
   delivery: HudDelivery | null;
   tree?: HudTree;
   thread?: HudThread;
   voice?: HudVoice;
};

export type Status = {
   wear: Wear;
   ready: boolean;
   seen: number;
   battery: number | null;
   ring: boolean;
};

export type Frame = {
   revision: number;
   mode: Mode;
   title: string;
   lines: string[];
   rightLines?: string[];
   footer?: string;
   review?: boolean;
   hud?: HudData;
   page: number;
   pages: number;
};

const MODES: readonly Mode[] = ['dashboard', 'queue', 'call', 'telegram', 'pulse', 'idle'];
const HUD_KINDS: readonly HudKind[] = [
   'dashboard', 'tree', 'thread', 'voice_dictate', 'voice_review', 'call', 'queue',
];

export class HttpError extends Error {
   constructor(readonly status: number) {
      super(`Tern HTTP ${status}`);
   }
}

async function post(path: '/pair' | '/frame' | '/gesture', body: object, token?: string) {
   const controller = new AbortController();
   const timer = setTimeout(() => controller.abort(), path === '/pair' ? 5000 : 950);
   try {
      const response = await fetch(`http://127.0.0.1:47621${path}`, {
         method: 'POST',
         credentials: 'omit',
         redirect: 'error',
         cache: 'no-store',
         referrerPolicy: 'no-referrer',
         signal: controller.signal,
         keepalive: path === '/frame' && 'wear' in body && body.wear === 'background',
         headers: {
            'Content-Type': 'application/json',
            ...(token ? { Authorization: `Bearer ${token}` } : {}),
         },
         body: JSON.stringify(body),
      });
      if (!response.ok) throw new HttpError(response.status);
      return (await response.json()) as unknown;
   } finally {
      clearTimeout(timer);
   }
}

export type StorageBridge = Pick<EvenAppBridge, 'getLocalStorage' | 'setLocalStorage'>;
export const TOKEN = 'ternToken';
export const WIDGET = 'ternWidget';

export async function pair(store: StorageBridge, code: string) {
   if (!/^\d{6}$/.test(code)) throw new Error('code');
   const data = await post('/pair', { code });
   if (!data || typeof data !== 'object' || !('token' in data) || !('widget' in data) ||
      typeof data.token !== 'string' || typeof data.widget !== 'string' ||
      !data.token.trim() || !data.widget.trim() || data.token === data.widget) throw new Error('pair');
   if (!(await store.setLocalStorage(WIDGET, data.widget))) throw new Error('storage');
   try {
      if (!(await store.setLocalStorage(TOKEN, data.token))) throw new Error('storage');
   } catch (error) {
      // Never leave the independently polled widget bound after a partial pairing.
      await store.setLocalStorage(WIDGET, '');
      throw error;
   }
   return data.token;
}

function isRecord(value: unknown): value is Record<string, unknown> {
   return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

function isStringArray(value: unknown): value is string[] {
   return Array.isArray(value) && value.every(item => typeof item === 'string');
}

function isNonNegInt(value: unknown): value is number {
   return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

function parseOptionalPct(value: unknown): number | null {
   if (value === undefined || value === null) return null;
   if (typeof value !== 'number' || !Number.isFinite(value)) throw new Error('frame');
   return Math.max(0, Math.min(100, Math.round(value)));
}

function parseHudSession(raw: unknown): HudSession {
   if (!isRecord(raw) || typeof raw.harness !== 'string' || typeof raw.name !== 'string' ||
      typeof raw.state !== 'string' || typeof raw.urgent !== 'boolean') {
      throw new Error('frame');
   }
   return { harness: raw.harness, name: raw.name, state: raw.state, urgent: raw.urgent };
}

function parseHudChat(raw: unknown): HudChat {
   if (!isRecord(raw) || typeof raw.id !== 'string' || typeof raw.name !== 'string' ||
      !isNonNegInt(raw.count) || typeof raw.age !== 'string' || typeof raw.preview !== 'string') {
      throw new Error('frame');
   }
   return { id: raw.id, name: raw.name, count: raw.count, age: raw.age, preview: raw.preview };
}

function parseHudDelivery(raw: unknown): HudDelivery | null {
   if (raw === undefined || raw === null) return null;
   if (!isRecord(raw) || typeof raw.app !== 'string' || typeof raw.text !== 'string') {
      throw new Error('frame');
   }
   return { app: raw.app, text: raw.text };
}

function parseHudTreeApp(raw: unknown): HudTreeApp {
   if (!isRecord(raw) || typeof raw.id !== 'string' || typeof raw.label !== 'string' ||
      typeof raw.sub !== 'string' || typeof raw.active !== 'boolean') {
      throw new Error('frame');
   }
   return { id: raw.id, label: raw.label, sub: raw.sub, active: raw.active };
}

function parseHudTreeChat(raw: unknown): HudTreeChat {
   if (!isRecord(raw) || typeof raw.id !== 'string' || typeof raw.name !== 'string' ||
      !isNonNegInt(raw.count) || typeof raw.age !== 'string' ||
      typeof raw.preview !== 'string' || typeof raw.selected !== 'boolean') {
      throw new Error('frame');
   }
   return {
      id: raw.id,
      name: raw.name,
      count: raw.count,
      age: raw.age,
      preview: raw.preview,
      selected: raw.selected,
   };
}

function parseHudTree(raw: unknown): HudTree {
   if (!isRecord(raw) || typeof raw.level !== 'string' ||
      !Array.isArray(raw.apps) || !Array.isArray(raw.chats)) {
      throw new Error('frame');
   }
   return {
      level: raw.level,
      apps: raw.apps.map(parseHudTreeApp),
      chats: raw.chats.map(parseHudTreeChat),
   };
}

function parseHudThreadMsg(raw: unknown): HudThreadMsg {
   if (!isRecord(raw) || typeof raw.sender !== 'string' || typeof raw.time !== 'string' ||
      typeof raw.text !== 'string' || typeof raw.latest !== 'boolean') {
      throw new Error('frame');
   }
   return { sender: raw.sender, time: raw.time, text: raw.text, latest: raw.latest };
}

function parseHudThread(raw: unknown): HudThread {
   if (!isRecord(raw) || typeof raw.app !== 'string' || typeof raw.chat !== 'string' ||
      !isNonNegInt(raw.count) || typeof raw.canReply !== 'boolean' || !Array.isArray(raw.messages)) {
      throw new Error('frame');
   }
   return {
      app: raw.app,
      chat: raw.chat,
      count: raw.count,
      canReply: raw.canReply,
      messages: raw.messages.map(parseHudThreadMsg),
   };
}

function parseHudVoice(raw: unknown): HudVoice {
   if (!isRecord(raw) || typeof raw.chat !== 'string' || typeof raw.stage !== 'string' ||
      !isNonNegInt(raw.elapsedSec) || typeof raw.text !== 'string') {
      throw new Error('frame');
   }
   return { chat: raw.chat, stage: raw.stage, elapsedSec: raw.elapsedSec, text: raw.text };
}

export function parseHud(raw: unknown): HudData {
   if (!isRecord(raw) || typeof raw.kind !== 'string' || !HUD_KINDS.includes(raw.kind as HudKind) ||
      typeof raw.date !== 'string' || typeof raw.time !== 'string' ||
      !isNonNegInt(raw.unreadTotal) || typeof raw.limitsSub !== 'string' ||
      typeof raw.usdtRub !== 'string' || !isNonNegInt(raw.ompCount) ||
      !isNonNegInt(raw.agyCount) || !isNonNegInt(raw.waitingCount) ||
      typeof raw.rtt !== 'string' || typeof raw.online !== 'boolean' ||
      !Array.isArray(raw.sessions) || !Array.isArray(raw.chats) ||
      !isNonNegInt(raw.selectedChat)) {
      throw new Error('frame');
   }
   const hud: HudData = {
      kind: raw.kind as HudKind,
      date: raw.date,
      time: raw.time,
      battery: parseOptionalPct(raw.battery),
      unreadTotal: raw.unreadTotal,
      weekPct: parseOptionalPct(raw.weekPct),
      limitsSub: raw.limitsSub,
      usdtRub: raw.usdtRub,
      ompCount: raw.ompCount,
      agyCount: raw.agyCount,
      waitingCount: raw.waitingCount,
      rtt: raw.rtt,
      online: raw.online,
      sessions: raw.sessions.map(parseHudSession),
      chats: raw.chats.map(parseHudChat),
      selectedChat: raw.selectedChat,
      delivery: parseHudDelivery(raw.delivery),
   };
   if (raw.tree !== undefined && raw.tree !== null) hud.tree = parseHudTree(raw.tree);
   if (raw.thread !== undefined && raw.thread !== null) hud.thread = parseHudThread(raw.thread);
   if (raw.voice !== undefined && raw.voice !== null) hud.voice = parseHudVoice(raw.voice);
   return hud;
}

export function parseFrame(raw: unknown): Frame {
   if (!isRecord(raw)) throw new Error('frame');
   const data = raw;
   if (typeof data.revision !== 'number' || !Number.isSafeInteger(data.revision) || data.revision < 0 ||
      typeof data.mode !== 'string' || !MODES.includes(data.mode as Mode) ||
      typeof data.title !== 'string' || !isStringArray(data.lines) ||
      typeof data.page !== 'number' || !Number.isSafeInteger(data.page) ||
      typeof data.pages !== 'number' || !Number.isSafeInteger(data.pages)) {
      throw new Error('frame');
   }
   const frame: Frame = {
      revision: data.revision,
      mode: data.mode as Mode,
      title: data.title,
      lines: data.lines,
      page: data.page,
      pages: data.pages,
   };
   if (data.rightLines !== undefined && data.rightLines !== null) {
      if (!isStringArray(data.rightLines)) throw new Error('frame');
      frame.rightLines = data.rightLines;
   }
   if (data.footer !== undefined && data.footer !== null) {
      if (typeof data.footer !== 'string') throw new Error('frame');
      frame.footer = data.footer;
   }
   if (data.review !== undefined && data.review !== null) {
      if (typeof data.review !== 'boolean') throw new Error('frame');
      frame.review = data.review;
   }
   if (data.hud !== undefined && data.hud !== null) {
      frame.hud = parseHud(data.hud);
   }
   return frame;
}

export type Link = {
   frame(status: Status): Promise<Frame>;
   gesture(revision: number, gesture: Gesture, source: InputSource, index: number | null): Promise<void>;
};

export function companion(token: string): Link {
   return {
      async frame(status: Status) {
         return parseFrame(await post('/frame', status, token));
      },
      async gesture(revision: number, gesture: Gesture, source: InputSource = 'unknown', index: number | null = null) {
         const result = await post('/gesture', { revision, gesture, source, index }, token);
         if (!result || typeof result !== 'object' || !('ok' in result) || result.ok !== true) {
            throw new Error('gesture');
         }
      },
   };
}
