import type { EvenAppBridge, LaunchSource } from '@evenrealities/even_hub_sdk';
import type { TraceEntry } from './trace';

export type Wear = 'worn' | 'off' | 'case' | 'charging' | 'unknown' | 'disconnected' | 'background';
export type Mode = 'dashboard' | 'queue' | 'call' | 'telegram' | 'pulse' | 'idle' | 'learn';
export type Gesture = 'up' | 'down' | 'select' | 'back' | 'exit' | 'hold_start' | 'hold_end' | 'menu';
export type InputSource = 'glasses_r' | 'glasses_l' | 'ring' | 'unknown';
export type GestureResultStatus = 'received' | 'executing' | 'applied' | 'stale' | 'rejected' | 'unknown';
export type AudioChunkPhase = 'chunk' | 'end' | 'cancel';

export type PluginScreen =
   | 'home'
   | 'queue'
   | 'sessions'
   | 'question'
   | 'ayugram'
   | 'thread'
   | 'dictation'
   | 'review'
   | 'delivery'
   | 'call'
   | 'pulse'
   | 'idle'
   | 'learn';

export type HudKind =
   | 'dashboard'
   | 'tree'
   | 'thread'
   | 'voice_dictate'
   | 'voice_review'
   | 'call'
   | 'queue'
   | 'learn';

export type SessionStatus = 'waiting' | 'blocked' | 'working';
export type SessionOrigin = 'owner' | 'agent_spawned' | 'unknown';

export type HudSession = {
   harness: string;
   name: string;
   state: string;
   urgent: boolean;
   id?: string;
   title?: string;
   status?: SessionStatus;
   activity?: string;
   turnStartedAt?: number;
   stateSince?: number;
   origin?: SessionOrigin;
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

export type MenuItemSpec = {
   id: number;
   name: string;
};

export type FrameListItem = {
   id: string;
   label: string;
   sub?: string;
   targetId?: string;
   badge?: string;
};

export type FocusCard = {
   status: string;
   header: string;
   detail: string;
   hint?: string;
   sessionId?: string;
};

export type FrameReceipt = {
   commandId?: string;
   status: GestureResultStatus;
   text?: string;
};

export type AudioPolicy = {
   pttAllowed: boolean;
   carlyCallActive?: boolean;
   sampleRate?: number;
   maxDurationMs?: number;
   silenceTimeoutMs?: number;
};

export type Status = {
   wear: Wear;
   ready: boolean;
   seen: number;
   battery: number | null;
   ring: boolean;
   launchSource?: LaunchSource;
   osOverlayOpen?: boolean;
};

export type Frame = {
   commands?: { version: 2; session: string };
   protocol?: 1;
   sectionTitle?: string;
   revision: number;
   interactionEpoch?: number;
   mode: Mode;
   screen?: PluginScreen;
   title: string;
   lines: string[];
   rightLines?: string[];
   footer?: string;
   review?: boolean;
   hud?: HudData;
   page: number;
   pages: number;
   focusId?: string;
   primaryAction?: string;
   menuItems?: MenuItemSpec[];
   listItems?: FrameListItem[];
   focusCard?: FocusCard;
   sessions?: HudSession[];
   receipt?: FrameReceipt;
   audioPolicy?: AudioPolicy;
   recoveryHint?: string;
};

export type GestureMeta = {
   session?: string;
   commandId?: string;
   interactionEpoch?: number;
   targetId?: string | null;
   listIndex?: number | null;
   menuItemId?: number | null;
   holdId?: string | null;
};

export type GestureResponse = {
   ok: boolean;
   status?: GestureResultStatus;
   revision?: number;
   receipt?: FrameReceipt;
};

const MODES: readonly Mode[] = ['dashboard', 'queue', 'call', 'telegram', 'pulse', 'idle', 'learn'];
const SCREENS: readonly PluginScreen[] = [
   'home', 'queue', 'sessions', 'question', 'ayugram',
   'thread', 'dictation', 'review', 'delivery', 'call', 'pulse', 'idle', 'learn',
];
const HUD_KINDS: readonly HudKind[] = [
   'dashboard', 'tree', 'thread', 'voice_dictate', 'voice_review', 'call', 'queue', 'learn',
];
const SESSION_STATUSES: readonly SessionStatus[] = ['waiting', 'blocked', 'working'];
const SESSION_ORIGINS: readonly SessionOrigin[] = ['owner', 'agent_spawned', 'unknown'];
const RESULT_STATUSES: readonly GestureResultStatus[] = ['received', 'executing', 'applied', 'stale', 'rejected', 'unknown'];

export class HttpError extends Error {
   constructor(readonly status: number) {
      super(`Tern HTTP ${status}`);
   }
}

async function post(path: '/pair' | '/frame' | '/gesture' | '/receipt' | '/trace', body: object, token?: string) {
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
      if (!response.ok && !(path === '/receipt' && (response.status === 409 || response.status === 400))) {
         throw new HttpError(response.status);
      }
      if (path === '/trace') return { ok: true };
      return (await response.json()) as unknown;
   } finally {
      clearTimeout(timer);
   }
}

async function postAudio(
   holdId: string,
   phase: AudioChunkPhase,
   pcm: Uint8Array,
   sampleRate: number,
   token: string,
): Promise<boolean> {
   const controller = new AbortController();
   const timer = setTimeout(() => controller.abort(), 1500);
   try {
      // Copy into an isolated ArrayBuffer so zeroing the caller's Uint8Array cannot race fetch body reads.
      const copy = new Uint8Array(pcm.byteLength);
      copy.set(pcm);
      const response = await fetch('http://127.0.0.1:47621/audio', {
         method: 'POST',
         credentials: 'omit',
         redirect: 'error',
         cache: 'no-store',
         referrerPolicy: 'no-referrer',
         signal: controller.signal,
         headers: {
            'Content-Type': 'application/octet-stream',
            Authorization: `Bearer ${token}`,
            'X-Hold-Id': holdId,
            'X-Sample-Rate': String(sampleRate),
            'X-Phase': phase,
         },
         body: copy,
      });
      copy.fill(0);
      if (!response.ok) throw new HttpError(response.status);
      return true;
   } finally {
      clearTimeout(timer);
   }
}

export type StorageBridge = Pick<EvenAppBridge, 'getLocalStorage' | 'setLocalStorage'>;
export const TOKEN = 'ternToken';
export const WIDGET = 'ternWidget';

export async function pair(store: StorageBridge, code: string, protocol?: 1) {
   if (!/^\d{6}$/.test(code)) throw new Error('code');
   const data = await post('/pair', { code, protocol });
   if (!data || typeof data !== 'object' || !('token' in data) || !('widget' in data) ||
      typeof data.token !== 'string' || typeof data.widget !== 'string' ||
      !data.token.trim() || !data.widget.trim() || data.token === data.widget) throw new Error('pair');
   const previous = await store.getLocalStorage(WIDGET);
   if (!(await store.setLocalStorage(WIDGET, data.widget))) throw new Error('storage');
   try {
      if (!(await store.setLocalStorage(TOKEN, data.token))) throw new Error('storage');
   } catch (error) {
      // Never leave the independently polled widget bound after a partial pairing.
      await store.setLocalStorage(WIDGET, previous || '');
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

function statusToRuLabel(status: SessionStatus): string {
   switch (status) {
      case 'waiting': return 'ЖДЁТ';
      case 'blocked': return 'БЛОК';
      case 'working': return 'РАБОТА';
   }
}

export function parseHudSession(raw: unknown): HudSession {
   if (!isRecord(raw) || typeof raw.harness !== 'string') {
      throw new Error('frame');
   }
   const hasLegacy = typeof raw.name === 'string' && typeof raw.state === 'string' && typeof raw.urgent === 'boolean';
   const hasV2 = typeof raw.title === 'string' && typeof raw.status === 'string' &&
      SESSION_STATUSES.includes(raw.status as SessionStatus);
   if (!hasLegacy && !hasV2) {
      throw new Error('frame');
   }
   const v2Status = typeof raw.status === 'string' && SESSION_STATUSES.includes(raw.status as SessionStatus)
      ? (raw.status as SessionStatus)
      : undefined;
   const name = typeof raw.name === 'string' ? raw.name : (raw.title as string);
   const state = typeof raw.state === 'string'
      ? raw.state
      : (v2Status ? statusToRuLabel(v2Status) : 'РАБОТА');
   const urgent = typeof raw.urgent === 'boolean'
      ? raw.urgent
      : (v2Status === 'waiting' || v2Status === 'blocked');

   const session: HudSession = { harness: raw.harness, name, state, urgent };
   if (typeof raw.id === 'string') session.id = raw.id;
   if (typeof raw.title === 'string') session.title = raw.title;
   if (v2Status !== undefined) session.status = v2Status;
   if (typeof raw.activity === 'string') session.activity = raw.activity;
   if (isNonNegInt(raw.turnStartedAt)) session.turnStartedAt = raw.turnStartedAt;
   if (isNonNegInt(raw.stateSince)) session.stateSince = raw.stateSince;
   if (typeof raw.origin === 'string' && SESSION_ORIGINS.includes(raw.origin as SessionOrigin)) {
      session.origin = raw.origin as SessionOrigin;
   }
   return session;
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

function parseMenuItem(raw: unknown): MenuItemSpec {
   if (!isRecord(raw) || !isNonNegInt(raw.id) || raw.id < 1 || raw.id > 7 || typeof raw.name !== 'string' || !raw.name) {
      throw new Error('frame');
   }
   return { id: raw.id, name: raw.name };
}

function parseListItem(raw: unknown): FrameListItem {
   if (!isRecord(raw) || typeof raw.id !== 'string' || typeof raw.label !== 'string') {
      throw new Error('frame');
   }
   const item: FrameListItem = { id: raw.id, label: raw.label };
   if (typeof raw.sub === 'string') item.sub = raw.sub;
   if (typeof raw.targetId === 'string') item.targetId = raw.targetId;
   if (typeof raw.badge === 'string') item.badge = raw.badge;
   return item;
}

function parseFocusCard(raw: unknown): FocusCard {
   if (!isRecord(raw) || typeof raw.status !== 'string' || typeof raw.header !== 'string' ||
      typeof raw.detail !== 'string') {
      throw new Error('frame');
   }
   const card: FocusCard = { status: raw.status, header: raw.header, detail: raw.detail };
   if (typeof raw.hint === 'string') card.hint = raw.hint;
   if (typeof raw.sessionId === 'string') card.sessionId = raw.sessionId;
   return card;
}

function parseReceipt(raw: unknown): FrameReceipt {
   if (!isRecord(raw) || typeof raw.status !== 'string' ||
      !RESULT_STATUSES.includes(raw.status as GestureResultStatus)) {
      throw new Error('frame');
   }
   const receipt: FrameReceipt = { status: raw.status as GestureResultStatus };
   if (typeof raw.commandId === 'string') receipt.commandId = raw.commandId;
   if (typeof raw.text === 'string') receipt.text = raw.text;
   return receipt;
}

function parseAudioPolicy(raw: unknown): AudioPolicy {
   if (!isRecord(raw) || typeof raw.pttAllowed !== 'boolean') {
      throw new Error('frame');
   }
   const policy: AudioPolicy = { pttAllowed: raw.pttAllowed };
   if (typeof raw.carlyCallActive === 'boolean') policy.carlyCallActive = raw.carlyCallActive;
   if (isNonNegInt(raw.sampleRate) && raw.sampleRate > 0) policy.sampleRate = raw.sampleRate;
   if (isNonNegInt(raw.maxDurationMs) && raw.maxDurationMs > 0) policy.maxDurationMs = raw.maxDurationMs;
   if (isNonNegInt(raw.silenceTimeoutMs) && raw.silenceTimeoutMs > 0) policy.silenceTimeoutMs = raw.silenceTimeoutMs;
   return policy;
}

export function parseHud(raw: unknown): HudData {
   if (!isRecord(raw) || typeof raw.kind !== 'string' || !HUD_KINDS.includes(raw.kind as HudKind) ||
      typeof raw.date !== 'string' || typeof raw.time !== 'string' ||
      !isNonNegInt(raw.unreadTotal) || typeof raw.limitsSub !== 'string' ||
      (raw.usdtRub !== undefined && typeof raw.usdtRub !== 'string') ||
      !isNonNegInt(raw.ompCount) ||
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
      usdtRub: typeof raw.usdtRub === 'string' ? raw.usdtRub : '',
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
   if (!isNonNegInt(data.revision) ||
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
   if (data.protocol !== undefined) {
      if (data.protocol !== 1) throw new Error('incompatible Tern protocol');
      frame.protocol = 1;
   }
   if (data.commands !== undefined) {
      const c = data.commands;
      if (!isRecord(c) || c.version !== 2 || typeof c.session !== 'string' ||
         !/^[0-9a-f]{32}$/.test(c.session) || !isNonNegInt(data.interactionEpoch)) throw new Error('commands');
      frame.commands = { version: 2, session: c.session };
   }
   if (data.sectionTitle !== undefined) {
      if (typeof data.sectionTitle !== 'string' || data.sectionTitle.length > 128) throw new Error('frame');
      frame.sectionTitle = data.sectionTitle;
   }
   if (data.interactionEpoch !== undefined && data.interactionEpoch !== null) {
      if (!isNonNegInt(data.interactionEpoch)) throw new Error('frame');
      frame.interactionEpoch = data.interactionEpoch;
   }
   if (data.screen !== undefined && data.screen !== null) {
      if (typeof data.screen !== 'string' || !SCREENS.includes(data.screen as PluginScreen)) {
         throw new Error('frame');
      }
      frame.screen = data.screen as PluginScreen;
   }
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
   if (data.focusId !== undefined && data.focusId !== null) {
      if (typeof data.focusId !== 'string') throw new Error('frame');
      frame.focusId = data.focusId;
   }
   if (data.primaryAction !== undefined && data.primaryAction !== null) {
      if (typeof data.primaryAction !== 'string') throw new Error('frame');
      frame.primaryAction = data.primaryAction;
   }
   if (data.menuItems !== undefined && data.menuItems !== null) {
      if (!Array.isArray(data.menuItems)) throw new Error('frame');
      frame.menuItems = data.menuItems.map(parseMenuItem);
   }
   if (data.listItems !== undefined && data.listItems !== null) {
      if (!Array.isArray(data.listItems)) throw new Error('frame');
      frame.listItems = data.listItems.map(parseListItem);
   }
   if (data.focusCard !== undefined && data.focusCard !== null) {
      frame.focusCard = parseFocusCard(data.focusCard);
   }
   if (data.sessions !== undefined && data.sessions !== null) {
      if (!Array.isArray(data.sessions)) throw new Error('frame');
      frame.sessions = data.sessions.map(parseHudSession);
   }
   if (data.receipt !== undefined && data.receipt !== null) {
      frame.receipt = parseReceipt(data.receipt);
   }
   if (data.audioPolicy !== undefined && data.audioPolicy !== null) {
      frame.audioPolicy = parseAudioPolicy(data.audioPolicy);
   }
   if (data.recoveryHint !== undefined && data.recoveryHint !== null) {
      if (typeof data.recoveryHint !== 'string') throw new Error('frame');
      frame.recoveryHint = data.recoveryHint;
   }
   return frame;
}

export function parseGestureResponse(raw: unknown): GestureResponse {
   if (!isRecord(raw) || typeof raw.ok !== 'boolean') {
      throw new Error('gesture');
   }
   const status = typeof raw.status === 'string' && RESULT_STATUSES.includes(raw.status as GestureResultStatus)
      ? (raw.status as GestureResultStatus)
      : undefined;
   if (!raw.ok && !status) {
      throw new Error('gesture');
   }
   const response: GestureResponse = { ok: raw.ok };
   if (status !== undefined) response.status = status;
   if (isNonNegInt(raw.revision)) response.revision = raw.revision;
   if (raw.receipt !== undefined && raw.receipt !== null) response.receipt = parseReceipt(raw.receipt);
   return response;
}

export type Link = {
   frame(status: Status): Promise<Frame>;
   receipt?(session: string, commandId: string): Promise<GestureResponse>;
   gesture(
      revision: number,
      gesture: Gesture,
      source: InputSource,
      index: number | null,
      meta?: GestureMeta,
   ): Promise<GestureResponse | void>;
   audio?(holdId: string, phase: AudioChunkPhase, pcm?: Uint8Array, sampleRate?: number): Promise<boolean>;
   trace?(entries: readonly TraceEntry[]): Promise<void>;
};

export function companion(token: string, pluginVersion?: string): Link {
   return {
      async frame(status: Status) {
         const body = pluginVersion ? { ...status, protocol: 1, pluginVersion } : status;
         return parseFrame(await post('/frame', body, token));
      },
      async receipt(session, commandId) {
         const result = parseGestureResponse(await post('/receipt', { session, commandId }, token));
         if (result.receipt?.commandId !== commandId) throw new Error('receipt');
         return result;
      },
      async gesture(
         revision: number,
         gesture: Gesture,
         source: InputSource = 'unknown',
         index: number | null = null,
         meta?: GestureMeta,
      ): Promise<GestureResponse> {
         const payload: Record<string, unknown> = { revision, gesture, source, index };
         if (meta) {
            if (meta.commandId !== undefined) payload.commandId = meta.commandId;
            if (meta.session !== undefined) payload.session = meta.session;
            if (meta.interactionEpoch !== undefined) payload.interactionEpoch = meta.interactionEpoch;
            if (meta.targetId !== undefined) payload.targetId = meta.targetId;
            if (meta.listIndex !== undefined) payload.listIndex = meta.listIndex;
            if (meta.menuItemId !== undefined) payload.menuItemId = meta.menuItemId;
            if (meta.holdId !== undefined) payload.holdId = meta.holdId;
         }
         return parseGestureResponse(await post('/gesture', payload, token));
      },
      async audio(
         holdId: string,
         phase: AudioChunkPhase,
         pcm: Uint8Array = new Uint8Array(0),
         sampleRate = 16000,
      ): Promise<boolean> {
         return postAudio(holdId, phase, pcm, sampleRate, token);
      },
      async trace(entries: readonly TraceEntry[]): Promise<void> {
         if (entries.length === 0) return;
         await post('/trace', { entries }, token).catch(() => undefined);
      },
   };
}
