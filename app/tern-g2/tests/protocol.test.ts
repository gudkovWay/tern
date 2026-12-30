import { afterEach, expect, mock, spyOn, test } from 'bun:test';
import { companion, HttpError, pair, TOKEN, WIDGET, type StorageBridge } from '../src/protocol';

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

test('widget capability is distinct from plugin bearer and never used for a gesture', async () => {
   const { bridge, values } = storage();
   const request = spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(Response.json({ token: 'a', widget: 'b' }))
      .mockResolvedValueOnce(Response.json({ ok: true }));
   const token = await pair(bridge, '123456');
   expect(values.get(TOKEN)).toBe('a');
   expect(values.get(WIDGET)).toBe('b');
   await companion(token).gesture(7, 'select');
   expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/gesture', expect.objectContaining({
      method: 'POST', redirect: 'error', body: '{"revision":7,"gesture":"select"}',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer a' },
   }));
});

test('phone frame modes retain millisecond revisions, page counters and Cyrillic lines', async () => {
   const request = spyOn(globalThis, 'fetch');
   const link = companion('token');
   const status = { wear: 'worn', ready: true, seen: 1_798_000_000_001 } as const;
   for (const mode of ['idle', 'call', 'pulse', 'list', 'read'] as const) {
      const frame = { revision: status.seen + 1, mode, title: 'Запись', lines: ['Сообщение'], page: 1, pages: 2 };
      request.mockResolvedValueOnce(Response.json(frame));
      expect(await link.frame(status)).toEqual(frame);
      expect(request).toHaveBeenLastCalledWith('http://127.0.0.1:47621/frame', expect.objectContaining({
         method: 'POST', body: JSON.stringify(status), credentials: 'omit', redirect: 'error',
      }));
   }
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
