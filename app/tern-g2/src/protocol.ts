import type { EvenAppBridge } from '@evenrealities/even_hub_sdk';

export type Wear = 'worn' | 'off' | 'case' | 'charging' | 'unknown' | 'disconnected' | 'background';
export type Mode = 'dashboard' | 'queue' | 'call' | 'telegram' | 'pulse' | 'idle';
export type Gesture = 'up' | 'down' | 'select' | 'back' | 'exit' | 'hold_start' | 'hold_end' | 'menu';
export type InputSource = 'glasses_r' | 'glasses_l' | 'ring' | 'unknown';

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
   page: number;
   pages: number;
};

const MODES: readonly Mode[] = ['dashboard', 'queue', 'call', 'telegram', 'pulse', 'idle'];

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

function isStringArray(value: unknown): value is string[] {
   return Array.isArray(value) && value.every(item => typeof item === 'string');
}

function parseFrame(raw: unknown): Frame {
   if (!raw || typeof raw !== 'object') throw new Error('frame');
   const data = raw as Record<string, unknown>;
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
