import { DeviceConnectType, type DeviceStatus } from '@evenrealities/even_hub_sdk';
import { afterEach, expect, mock, spyOn, test } from 'bun:test';
import { battery } from '../src/even';
import {
   companion, HttpError, pair, parseFrame, TOKEN, WIDGET,
   type Frame, type Gesture, type HudData, type InputSource, type Mode, type Status, type StorageBridge,
} from '../src/protocol';

function storage() {
   const values = new Map<string, string>();
   const bridge: StorageBridge = {
      async getLocalStorage(key) { return values.get(key) ?? ''; },
      async setLocalStorage(key, value) { values.set(key, value); return true; },
   };
   return { values, bridge };
}

afterEach(() => { mock.restore(); });

test('six digits including a leading zero; rejected pairing is not repeated or saved', async () => {
   const request = spyOn(globalThis, 'fetch').mockResolvedValue(new Response(null, { status: 401 }));
   const { bridge, values } = storage();
   await expect(pair(bridge, 'abc123')).rejects.toThrow('code');
   await expect(pair(bridge, '012345')).rejects.toBeInstanceOf(HttpError);
   expect(request).toHaveBeenCalledTimes(1);
   expect(request).toHaveBeenCalledWith('http://127.0.0.1:47621/pair', expect.objectContaining({
      method: 'POST', redirect: 'error', body: '{"code":"012345"}', headers: { 'Content-Type': 'application/json' },
   }));
   expect(values.size).toBe(0);
});

test('widget capability is distinct from plugin bearer; gestures include source and index', async () => {
   const { bridge, values } = storage();
   const request = spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ token: 'a', widget: 'b' }))
      .mockResolvedValueOnce(Response.json({ ok: true }))
      .mockResolvedValueOnce(Response.json({ ok: true }));
   const token = await pair(bridge, '123456');
   expect(values.get(TOKEN)).toBe('a');
   expect(values.get(WIDGET)).toBe('b');

   const link = companion(token);
   await link.gesture(7, 'select', 'ring', null);
   expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/gesture', expect.objectContaining({
      method: 'POST', redirect: 'error',
      body: '{"revision":7,"gesture":"select","source":"ring","index":null}',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer a' },
   }));

   await link.gesture(8, 'menu', 'glasses_l', 3);
   expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/gesture', expect.objectContaining({
      method: 'POST', redirect: 'error',
      body: '{"revision":8,"gesture":"menu","source":"glasses_l","index":3}',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer a' },
   }));
});

test('all gesture kinds and input sources serialize to the wire contract', async () => {
   const request = spyOn(globalThis, 'fetch');
   const link = companion('tok');
   const gestures: Gesture[] = ['up', 'down', 'select', 'back', 'exit', 'hold_start', 'hold_end', 'menu'];
   const sources: InputSource[] = ['glasses_r', 'glasses_l', 'ring', 'unknown'];
   for (let i = 0; i < gestures.length; i++) {
      const gesture = gestures[i]!;
      const source = sources[i % sources.length]!;
      const index = gesture === 'menu' ? 2 : null;
      request.mockResolvedValueOnce(Response.json({ ok: true }));
      await link.gesture(i + 1, gesture, source, index);
      expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/gesture', expect.objectContaining({
         body: JSON.stringify({ revision: i + 1, gesture, source, index }),
      }));
   }
});

test('frame wire contract covers all modes, battery, ring, rightLines, footer, and review', async () => {
   const request = spyOn(globalThis, 'fetch');
   const link = companion('token');
   const status: Status = { wear: 'worn', ready: true, seen: 1_798_000_000_001, battery: 84, ring: true };
   const modes: Mode[] = ['dashboard', 'queue', 'call', 'telegram', 'pulse', 'idle'];
   for (const mode of modes) {
      const frame: Frame = {
         revision: status.seen + 1,
         mode,
         title: 'Сводка',
         lines: ['CLAUDE 72%'],
         ...(mode === 'dashboard' ? { rightLines: ['АГЕНТЫ 3'] } : {}),
         ...(mode === 'queue' ? { review: true } : {}),
         ...(mode !== 'idle' && mode !== 'pulse' ? { footer: 'Тап: открыть' } : {}),
         page: 1,
         pages: 2,
      };
      request.mockResolvedValueOnce(Response.json(frame));
      expect(await link.frame(status)).toEqual(frame);
      expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/frame', expect.objectContaining({
         method: 'POST', body: JSON.stringify(status), credentials: 'omit', redirect: 'error',
      }));
   }
});

test('frame validation rejects legacy or malformed payloads and tolerates null optionals', async () => {
   const request = spyOn(globalThis, 'fetch');
   const link = companion('token');
   const status: Status = { wear: 'worn', ready: true, seen: 0, battery: null, ring: false };

   request.mockResolvedValueOnce(Response.json({
      revision: 1, mode: 'read', title: 'Old', lines: [], page: 1, pages: 1,
   }));
   await expect(link.frame(status)).rejects.toThrow('frame');

   request.mockResolvedValueOnce(Response.json({
      revision: 2, mode: 'dashboard', title: 'Ok', lines: ['A'], rightLines: [123], page: 1, pages: 1,
   }));
   await expect(link.frame(status)).rejects.toThrow('frame');

   request.mockResolvedValueOnce(Response.json({
      revision: 3, mode: 'queue', title: 'Ok', lines: ['A'], rightLines: null, footer: null, review: null, page: 1, pages: 1,
   }));
   expect(await link.frame(status)).toEqual({
      revision: 3, mode: 'queue', title: 'Ok', lines: ['A'], page: 1, pages: 1,
   });
});

test('invalid capability pair and SDK write refusal fail closed', async () => {
   const { bridge, values } = storage();
   spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ token: 'a', widget: 'a' }))
      .mockResolvedValueOnce(Response.json({ token: 'a', widget: 'b' }));
   await expect(pair(bridge, '123456')).rejects.toThrow('pair');
   expect(values.size).toBe(0);
   bridge.setLocalStorage = async (key, value) => {
      if (key === TOKEN) return false;
      values.set(key, value);
      return true;
   };
   await expect(pair(bridge, '123456')).rejects.toThrow('storage');
   expect(values.get(WIDGET)).toBe('');
});

test('clamped integer battery levels serialize cleanly over /frame and /gesture surfaces HTTP 409', async () => {
   const request = spyOn(globalThis, 'fetch');
   const link = companion('token');
   const okFrame: Frame = {
      revision: 1, mode: 'idle', title: '', lines: [], page: 1, pages: 1,
   };

   for (const [raw, expected] of [
      [83.6, 84],
      [-12.4, 0],
      [140.9, 100],
      [Number.NaN, null],
   ] as const) {
      const level = battery({ sn: 'g2', connectType: DeviceConnectType.Connected, batteryLevel: raw } as DeviceStatus);
      expect(level).toBe(expected);
      const status: Status = { wear: 'worn', ready: true, seen: 0, battery: level, ring: false };
      request.mockResolvedValueOnce(Response.json(okFrame));
      await link.frame(status);
      expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/frame', expect.objectContaining({
         body: JSON.stringify(status),
      }));
   }

   request.mockResolvedValueOnce(new Response(null, { status: 409 }));
   try {
      await link.gesture(1, 'select', 'glasses_r', null);
      throw new Error('expected 409');
   } catch (error) {
      expect(error).toBeInstanceOf(HttpError);
      expect((error as HttpError).status).toBe(409);
   }
});

test('frame wire contract parses full camelCase HudData for dashboard, tree, thread, and voice modes', () => {
   const baseHud: HudData = {
      kind: 'dashboard',
      date: 'ЧТ 31 ДЕК',
      time: '20:27',
      battery: 100,
      unreadTotal: 5,
      weekPct: 64,
      limitsSub: 'CDX 37% · AGY 0%',
      usdtRub: '88.1₽',
      ompCount: 2,
      agyCount: 3,
      waitingCount: 1,
      rtt: 'OK <50ms',
      online: true,
      sessions: [{ harness: 'AGY', name: 'tern-g2', state: 'ЖДЁТ', urgent: true }],
      chats: [{ id: 'c1', name: 'Алекс', count: 3, age: '2м', preview: 'Кофе?' }],
      selectedChat: 0,
      delivery: { app: 'OZON ДОСТАВКА', text: 'Курьер через 4 мин' },
   };

   const parsedDash = parseFrame({
      revision: 10,
      mode: 'dashboard',
      title: 'TERN · HUD',
      lines: ['20:27'],
      rightLines: ['Алекс (3)'],
      footer: 'Hold',
      page: 1,
      pages: 1,
      hud: baseHud,
   });
   expect(parsedDash.hud).toEqual(baseHud);

   const parsedTree = parseFrame({
      revision: 11,
      mode: 'telegram',
      title: 'ДЕРЕВО',
      lines: [],
      page: 1,
      pages: 1,
      hud: {
         ...baseHud,
         kind: 'tree',
         battery: null,
         weekPct: null,
         delivery: null,
         tree: {
            level: 'apps',
            apps: [{ id: 'ayugram', label: 'AyuGram', sub: '3 чата', active: true }],
            chats: [{ id: 'c1', name: 'Алекс', count: 3, age: '2м', preview: 'Привет', selected: true }],
         },
      },
   });
   expect(parsedTree.hud?.tree?.apps[0]?.label).toBe('AyuGram');
   expect(parsedTree.hud?.battery).toBeNull();
   expect(parsedTree.hud?.delivery).toBeNull();

   const parsedThread = parseFrame({
      revision: 12,
      mode: 'telegram',
      title: 'ЧАТ',
      lines: [],
      page: 1,
      pages: 1,
      hud: {
         ...baseHud,
         kind: 'thread',
         thread: {
            app: 'AyuGram',
            chat: 'Алекс',
            count: 2,
            canReply: true,
            messages: [{ sender: 'Алекс', time: '19:14', text: 'Выходишь?', latest: true }],
         },
      },
   });
   expect(parsedThread.hud?.thread?.canReply).toBe(true);
   expect(parsedThread.hud?.thread?.messages[0]?.latest).toBe(true);

   const parsedVoice = parseFrame({
      revision: 13,
      mode: 'telegram',
      title: 'ПРОВЕРКА',
      lines: [],
      review: true,
      page: 1,
      pages: 1,
      hud: {
         ...baseHud,
         kind: 'voice_review',
         voice: { chat: 'Алекс', stage: 'review', elapsedSec: 9, text: 'Выхожу!' },
      },
   });
   expect(parsedVoice.hud?.voice).toEqual({ chat: 'Алекс', stage: 'review', elapsedSec: 9, text: 'Выхожу!' });

   // Malformed hud kind or negative counts fail closed
   expect(() => parseFrame({
      revision: 14, mode: 'dashboard', title: '', lines: [], page: 1, pages: 1,
      hud: { ...baseHud, kind: 'bogus' },
   })).toThrow('frame');
   expect(() => parseFrame({
      revision: 15, mode: 'dashboard', title: '', lines: [], page: 1, pages: 1,
      hud: { ...baseHud, unreadTotal: -1 },
   })).toThrow('frame');
});
