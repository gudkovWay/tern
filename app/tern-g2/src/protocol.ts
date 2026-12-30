import type { EvenAppBridge } from '@evenrealities/even_hub_sdk';

export type Wear = 'worn' | 'off' | 'case' | 'charging' | 'unknown' | 'disconnected' | 'background';
export type Gesture = 'up' | 'down' | 'select' | 'back' | 'exit';
export type Status = { wear: Wear; ready: boolean; seen: number };
export type Frame = {
   revision: number;
   mode: 'idle' | 'call' | 'pulse' | 'read' | 'list';
   title: string;
   lines: string[];
   page: number;
   pages: number;
};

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

export type Link = {
   frame(status: Status): Promise<Frame>;
   gesture(revision: number, gesture: Gesture): Promise<void>;
};

export function companion(token: string): Link {
   return {
      async frame(status: Status) {
         const data = (await post('/frame', status, token)) as Frame;
         if (!data || !Number.isSafeInteger(data.revision) || data.revision < 0 ||
            !['idle', 'call', 'pulse', 'read', 'list'].includes(data.mode) ||
            typeof data.title !== 'string' || !Array.isArray(data.lines) ||
            !data.lines.every(line => typeof line === 'string') ||
            !Number.isSafeInteger(data.page) || !Number.isSafeInteger(data.pages)) throw new Error('frame');
         return data;
      },
      async gesture(revision: number, gesture: Gesture) {
         const result = await post('/gesture', { revision, gesture }, token);
         if (!result || typeof result !== 'object' || !('ok' in result) || result.ok !== true) throw new Error('gesture');
      },
   };
}
