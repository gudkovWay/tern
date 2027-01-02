import { readFileSync } from 'node:fs';
import { DeviceConnectType, type DeviceStatus } from '@evenrealities/even_hub_sdk';
import { afterEach, expect, mock, spyOn, test } from 'bun:test';
import { battery } from '../src/even';
import contract from './command-v2.json';
import {
   companion, HttpError, pair, parseFrame, parseGestureResponse, TOKEN, WIDGET,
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

test('installed plugin announces its release and rejects unsupported frame protocols', async () => {
   const frame: Frame = { protocol: 1, sectionTitle: 'Задачи', revision: 1, mode: 'dashboard', title: '', lines: [], page: 0, pages: 1 };
   const status: Status = { wear: 'worn', ready: true, seen: 0, battery: null, ring: false };
   const request = spyOn(globalThis, 'fetch').mockResolvedValueOnce(Response.json(frame));
   expect(await companion('token', '0.1.6').frame(status)).toEqual(frame);
   expect(request.mock.calls[0]?.[1]?.body).toBe(JSON.stringify({ ...status, protocol: 1, pluginVersion: '0.1.6' }));
   expect(() => parseFrame({ ...frame, protocol: 2 })).toThrow('incompatible');
});

test('bound command protocol rejects malformed capabilities and mismatched receipts', async () => {
   const { session } = contract;
   for (const status of [...contract.pending, ...contract.terminal]) {
      expect<string | undefined>(parseGestureResponse({ ok: status === 'applied', status }).status).toBe(status);
   }
   const frame: Frame = {
      protocol: 1, commands: { version: 2, session }, revision: 12, interactionEpoch: 7,
      mode: 'queue', title: '', lines: [], page: 1, pages: 1,
   };
   expect(parseFrame(frame)).toEqual(frame);
   expect(() => parseFrame({ ...frame, commands: { session, version: 3 } })).toThrow('commands');
   expect(() => parseFrame({ ...frame, interactionEpoch: undefined })).toThrow('commands');
   const request = spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ ok: false, status: 'received' }))
      .mockResolvedValueOnce(Response.json({ ok: false, status: 'executing', receipt: { commandId: 'a', status: 'executing' } }))
      .mockResolvedValueOnce(Response.json({ ok: true, status: 'applied', receipt: { commandId: 'b', status: 'applied' } }));
   const link = companion('private');
   expect((await link.gesture(12, 'select', 'ring', 0, { session, interactionEpoch: 7, commandId: 'a' }))?.status).toBe('received');
   expect((await link.receipt!(session, 'a')).status).toBe('executing');
   expect(request.mock.calls[1]?.[0]).toBe('http://127.0.0.1:47621/receipt');
   await expect(link.receipt!(session, 'a')).rejects.toThrow('receipt');
});

test('SDK write failure preserves a working pair', async () => {
   const { bridge, values } = storage();
   values.set(WIDGET, 'current-widget');
   values.set(TOKEN, 'current-token');
   bridge.setLocalStorage = async (key, value) => {
      if (key === TOKEN) return false;
      values.set(key, value);
      return true;
   };
   const request = spyOn(globalThis, 'fetch').mockResolvedValueOnce(Response.json({ token: 'a', widget: 'b' }));
   await expect(pair(bridge, '012345', 1)).rejects.toThrow('storage');
   expect(request.mock.calls[0]?.[1]?.body).toBe('{"code":"012345","protocol":1}');
   expect(values.get(WIDGET)).toBe('current-widget');
   expect(values.get(TOKEN)).toBe('current-token');
});

test('app.json declares version 0.1.10, package_id, and both network and g2-microphone permissions cleanly', () => {
   const manifest = JSON.parse(readFileSync(new URL('../app.json', import.meta.url), 'utf8')) as {
      package_id: string;
      version: string;
      permissions: Array<{ name: string; desc: string; whitelist?: string[] }>;
   };
   expect(manifest.package_id).toBe('so.stencil.tern.g2');
   expect(manifest.version).toBe('0.1.10');
   const names = manifest.permissions.map(p => p.name);
   expect(names).toContain('network');
   expect(names).toContain('g2-microphone');
   const mic = manifest.permissions.find(p => p.name === 'g2-microphone')!;
   expect(mic.desc.length).toBeGreaterThan(0);
   expect(mic.desc.length).toBeLessThanOrEqual(300);
});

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

test('widget capability is distinct from plugin bearer; gestures include source, index, and optional v2 metadata', async () => {
   const { bridge, values } = storage();
   const request = spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ token: 'a', widget: 'b' }))
      .mockResolvedValueOnce(Response.json({ ok: true }))
      .mockResolvedValueOnce(Response.json({ ok: true, status: 'applied', revision: 9 }))
      .mockResolvedValueOnce(Response.json({ ok: false, status: 'stale', revision: 10 }));
   const token = await pair(bridge, '123456');
   expect(values.get(TOKEN)).toBe('a');
   expect(values.get(WIDGET)).toBe('b');

   const link = companion(token);
   // Legacy 4-arg gesture remains wire-compatible
   await link.gesture(7, 'select', 'ring', null);
   expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/gesture', expect.objectContaining({
      method: 'POST', redirect: 'error',
      body: '{"revision":7,"gesture":"select","source":"ring","index":null}',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer a' },
   }));

   // Extended v2 metadata (commandId, interactionEpoch, targetId, listIndex, menuItemId, holdId)
   const res = await link.gesture(8, 'menu', 'glasses_l', 3, {
      commandId: 'cmd-1',
      interactionEpoch: 2,
      menuItemId: 3,
   });
   expect(res).toEqual({ ok: true, status: 'applied', revision: 9 });
   expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/gesture', expect.objectContaining({
      method: 'POST', redirect: 'error',
      body: '{"revision":8,"gesture":"menu","source":"glasses_l","index":3,"commandId":"cmd-1","interactionEpoch":2,"menuItemId":3}',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer a' },
   }));

   // Explicit v2 non-ok status ('stale' | 'rejected' | 'unknown') parses cleanly without throwing
   const staleRes = await link.gesture(8, 'select', 'ring', 0, {
      commandId: 'cmd-2',
      targetId: 'ayugram',
      listIndex: 0,
   });
   expect(staleRes).toEqual({ ok: false, status: 'stale', revision: 10 });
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

test('POST /audio streams 16 kHz PCM16LE with X-Hold-Id, X-Sample-Rate, and X-Phase headers', async () => {
   const request = spyOn(globalThis, 'fetch').mockResolvedValue(new Response(null, { status: 200 }));
   const link = companion('secret-tok');
   const pcm = new Uint8Array([1, 2, 3, 4, 5, 6]);
   expect(await link.audio!('hold-42', 'chunk', pcm, 16000)).toBe(true);
   expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/audio', expect.objectContaining({
      method: 'POST',
      credentials: 'omit',
      redirect: 'error',
      headers: {
         'Content-Type': 'application/octet-stream',
         Authorization: 'Bearer secret-tok',
         'X-Hold-Id': 'hold-42',
         'X-Sample-Rate': '16000',
         'X-Phase': 'chunk',
      },
   }));

   expect(await link.audio!('hold-42', 'end', new Uint8Array(0), 16000)).toBe(true);
   expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/audio', expect.objectContaining({
      headers: expect.objectContaining({
         'X-Hold-Id': 'hold-42',
         'X-Phase': 'end',
      }),
   }));
});

test('frame wire contract covers all modes, v2 optional Astra v3 fields, and rich HudSession', async () => {
   const request = spyOn(globalThis, 'fetch');
   const link = companion('token');
   const status: Status = { wear: 'worn', ready: true, seen: 1_798_000_000_001, battery: 84, ring: true };
   const modes: Mode[] = ['dashboard', 'queue', 'call', 'telegram', 'pulse', 'idle'];
   for (const mode of modes) {
      const frame: Frame = {
         revision: status.seen + 1,
         mode,
         title: 'Сводка',
         lines: ['CDX 37%'],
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

   // Full v2 Astra v3 Frame payload
   const v2Frame = parseFrame({
      revision: 42,
      interactionEpoch: 7,
      mode: 'dashboard',
      screen: 'home',
      title: 'Tern',
      lines: [],
      page: 1,
      pages: 1,
      focusId: 'ayugram',
      primaryAction: 'open',
      menuItems: [
         { id: 1, name: 'Домой' },
         { id: 2, name: 'Запросы' },
      ],
      listItems: [
         { id: 'ayugram', label: 'AyuGram (2)', targetId: 'ayugram' },
         { id: 'queue', label: 'Запросы Tern', targetId: 'queue' },
      ],
      focusCard: {
         status: 'ЖДЁТ',
         header: 'AGY · G2 · 4м',
         detail: '2 или 3 ряда?',
         hint: 'Свайп: выбор',
         sessionId: 'pane-1',
      },
      sessions: [{
         id: 'pane-1',
         harness: 'AGY',
         title: 'Виджет G2',
         status: 'waiting',
         activity: '2 или 3 ряда?',
         turnStartedAt: 1700000000000,
         stateSince: 1700000100000,
         origin: 'owner',
      }],
      receipt: { commandId: 'cmd-7', status: 'applied', text: 'Отправлено' },
      audioPolicy: { pttAllowed: true, carlyCallActive: false, sampleRate: 16000, maxDurationMs: 30000, silenceTimeoutMs: 8000 },
   });
   expect(v2Frame.screen).toBe('home');
   expect(v2Frame.interactionEpoch).toBe(7);
   expect(v2Frame.focusId).toBe('ayugram');
   expect(v2Frame.listItems).toHaveLength(2);
   expect(v2Frame.sessions?.[0]).toMatchObject({
      id: 'pane-1',
      harness: 'AGY',
      name: 'Виджет G2',
      title: 'Виджет G2',
      status: 'waiting',
      state: 'ЖДЁТ',
      urgent: true,
      origin: 'owner',
   });
   expect(v2Frame.audioPolicy?.pttAllowed).toBe(true);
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

   // Invalid menuItem id=0 and id>7 fail closed (SDK valid range is 1..=7)
   expect(() => parseFrame({
      revision: 2, mode: 'dashboard', title: 'Ok', lines: [], page: 1, pages: 1,
      menuItems: [{ id: 0, name: 'Bad' }],
   })).toThrow('frame');
   expect(() => parseFrame({
      revision: 2, mode: 'dashboard', title: 'Ok', lines: [], page: 1, pages: 1,
      menuItems: [{ id: 8, name: 'TooHigh' }],
   })).toThrow('frame');
   expect(() => parseFrame({
      revision: 2, mode: 'dashboard', screen: 'unknown_screen', title: 'Ok', lines: [], page: 1, pages: 1,
   })).toThrow('frame');

   request.mockResolvedValueOnce(Response.json({
      revision: 3, mode: 'queue', title: 'Ok', lines: ['A'], rightLines: null, footer: null, review: null, page: 1, pages: 1,
   }));
   expect(await link.frame(status)).toEqual({
      revision: 3, mode: 'queue', title: 'Ok', lines: ['A'], page: 1, pages: 1,
   });

   expect(() => parseGestureResponse({ ok: false })).toThrow('gesture');
   expect(parseGestureResponse({ ok: false, status: 'unknown' })).toEqual({ ok: false, status: 'unknown' });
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
      usdtRub: '',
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
      title: 'Tern',
      lines: [],
      page: 1,
      pages: 1,
      hud: baseHud,
   });
   expect(parsedDash.hud).toEqual(baseHud);

   const parsedTree = parseFrame({
      revision: 11,
      mode: 'telegram',
      title: 'AyuGram',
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
            level: 'chats',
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
