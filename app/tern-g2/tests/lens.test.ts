import { evenHubEventFromJson, OsEventTypeList as Event } from '@evenrealities/even_hub_sdk';
import { getTextWidth, measureTextWrap } from '@evenrealities/pretext';
import { expect, test } from 'bun:test';
import { handleEvent, observe } from '../src/even';
import { Lens, layout, type Device, type Page } from '../src/lens';
import { HttpError, type Frame, type Gesture, type Link, type Status } from '../src/protocol';

const worn: Device = { sn: 'g2', wear: 'worn' };
const frame: Frame = { revision: 1, mode: 'pulse', title: 'Запись', lines: ['А2 · Телефон'], page: 1, pages: 1 };
// Only drain local promises; no host, radios, timers or network.
async function settle() {
   for (let i = 0; i < 10; i++) await Promise.resolve();
}

function fixture() {
   let time = 0;
   const writes: (Frame | null)[] = [];
   const requests: Status[] = [];
   const gestures: [number, Gesture][] = [];
   const events: string[] = [];
   const page: Page = {
      async snapshot() { return worn; },
      async start() { events.push('start'); return true; },
      async show(value) { writes.push(value); return true; },
      exit() { events.push('dialog'); },
   };
   const link: Link = {
      async frame(status) { requests.push(status); return frame; },
      async gesture(revision, gesture) { gestures.push([revision, gesture]); },
   };
   const lens = new Lens(page, () => events.push('expired'), () => {}, () => time);
   async function tick() {
      time += 1000;
      lens.tick();
      await settle();
   }
   async function open() {
      lens.connect(link);
      await settle();
      await tick();
   }
   return { page, link, lens, writes, requests, gestures, events, tick, open };
}

test('no content or gestures until startup is acknowledged; startup refusal is not retried', async () => {
   const f = fixture();
   f.page.start = async () => { f.events.push('refused'); return false; };
   await f.open();
   await f.tick();
   await f.lens.input('select');
   expect(f.requests.every(r => !r.ready && r.seen === 0)).toBe(true);
   expect(f.events).toEqual(['refused']);
   expect(f.gestures).toEqual([]);
   expect(f.writes).toEqual([]);
});

test('case never starts the display; a callback defeats a late worn snapshot and another serial is ignored', async () => {
   const f = fixture();
   f.page.snapshot = async () => ({ ...worn, wear: 'case' });
   await f.open();
   const old = Promise.withResolvers<Device>();
   f.page.snapshot = () => old.promise;
   await f.tick();
   f.lens.changed({ ...worn, wear: 'off' });
   f.lens.changed({ sn: 'ring', wear: 'worn' });
   old.resolve(worn);
   await settle();
   expect(f.events).toEqual([]);
   expect(f.writes).toEqual([]);
});

test('hiding the phone does not exit a live glasses page; leaving the plugin clears it', async () => {
   const f = fixture();
   const phone = Object.assign(new EventTarget(), { hidden: false });
   const page = new EventTarget();
   const tick = observe({
      onEvenHubEvent() { return () => {}; },
      onDeviceStatusChanged() { return () => {}; },
   }, f.lens, phone, page);
   try {
      await f.open();
      phone.hidden = true;
      phone.dispatchEvent(new globalThis.Event('visibilitychange'));
      await settle();
      expect(f.requests.at(-1)?.wear).toBe('worn');
      expect(f.writes).toEqual([frame]);
      page.dispatchEvent(new globalThis.Event('pagehide'));
      await settle();
      expect(f.writes.at(-1)).toBeNull();
      expect(f.requests.at(-1)?.wear).toBe('background');
   } finally {
      clearInterval(tick);
   }
});

test('negative device event clears immediately, invalidates an outstanding frame and disables taps', async () => {
   const f = fixture();
   await f.open();
   expect(f.requests[0]).toEqual({ wear: 'unknown', ready: false, seen: 0 });
   expect(f.writes).toEqual([frame]);
   const late = Promise.withResolvers<Frame>();
   f.link.frame = () => late.promise;
   await f.tick();
   f.lens.changed({ ...worn, wear: 'disconnected' });
   late.resolve({ ...frame, revision: 2 });
   await settle();
   await f.lens.input('select');
   expect(f.writes).toEqual([frame, null]);
   expect(f.gestures).toEqual([]);
});

test('a stalled SDK write cannot acknowledge the frame or overtake a background clear', async () => {
   const f = fixture();
   const pending = Promise.withResolvers<boolean>();
   f.page.show = async value => { f.writes.push(value); return value ? pending.promise : true; };
   await f.open();
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(0);
   f.lens.visible(false);
   await f.tick();
   await f.tick();
   expect(f.requests.filter(r => r.wear === 'background')).toEqual([{ wear: 'background', ready: false, seen: 0 }]);
   expect(f.writes).toEqual([frame]);
   pending.resolve(true);
   await settle();
   expect(f.writes).toEqual([frame, null]);
   f.lens.visible(true);
   await settle();
   expect(f.requests.at(-1)).toEqual({ wear: 'unknown', ready: false, seen: 0 });
   await f.tick();
   expect(f.writes).toEqual([frame, null, frame]);
});

test('rejected display update never advances seen; retry only from a fresh frame', async () => {
   const f = fixture();
   f.page.show = async value => { f.writes.push(value); return !value || f.writes.length > 1; };
   await f.open();
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(0);
   expect(f.writes).toEqual([frame, null, frame]);
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(1);
});

test('late network response, replay and duplicate cannot roll back the acknowledged revision', async () => {
   const f = fixture();
   await f.open();
   const delayed = Promise.withResolvers<Frame>();
   f.link.frame = () => delayed.promise;
   await f.tick();
   const newer = { ...frame, revision: 3 };
   f.link.frame = async () => newer;
   await f.tick();
   delayed.resolve({ ...frame, revision: 2 });
   await f.tick();
   f.link.frame = async () => frame;
   await f.tick();
   await f.lens.input('up');
   expect(f.writes).toEqual([frame, newer]);
   expect(f.gestures).toEqual([[3, 'up']]);
});

for (const source of ['device', 'companion']) {
   test(`${source} silence for three periods blanks the lens and blocks gestures`, async () => {
      const f = fixture();
      await f.open();
      if (source === 'device') f.page.snapshot = () => new Promise(() => {});
      else f.link.frame = async () => { throw new Error('offline'); };
      await f.tick();
      await f.tick();
      expect(f.writes).toEqual([frame]);
      await f.tick();
      await f.lens.input('down');
      expect(f.writes).toEqual([frame, null]);
      expect(f.gestures).toEqual([]);
   });
}

test('tap selects, double tap opens system dialog at root and goes back on a subpage', async () => {
   const f = fixture();
   await f.open();
   await f.lens.input('select');
   await f.lens.input('double');
   f.link.frame = async () => ({ ...frame, revision: 2, mode: 'read' });
   await f.tick();
   await f.lens.input('down');
   await f.lens.input('double');
   expect(f.gestures).toEqual([[1, 'select'], [1, 'exit'], [2, 'down'], [2, 'back']]);
   expect(f.events).toEqual(['start', 'dialog']);
});

test('SDK routes text boundary swipes, system taps and system exit without phantom clicks', async () => {
   const f = fixture();
   await f.open();
   async function send(type: string, jsonData: Record<string, unknown>) {
      handleEvent(evenHubEventFromJson({ type, jsonData }), f.lens, active => f.lens.visible(active));
      await settle();
   }
   await send('textEvent', { containerID: 1, eventType: Event.CLICK_EVENT });
   await send('textEvent', { containerID: 2, eventType: Event.SCROLL_TOP_EVENT });
   await send('sysEvent', { eventType: Event.LONG_PRESS_EVENT });
   expect(f.gestures).toEqual([]);
   await send('textEvent', { containerID: 1, eventType: Event.SCROLL_BOTTOM_EVENT });
   await send('sysEvent', { eventSource: 1 });
   expect(f.gestures).toEqual([[1, 'down'], [1, 'select']]);
   await send('sysEvent', { eventType: Event.SYSTEM_EXIT_EVENT });
   expect(f.writes.at(-1)).toBeNull();
   expect(f.requests.at(-1)).toEqual({ wear: 'background', ready: false, seen: 0 });
});

test('409 refreshes without replay; 401 revokes link and stops polling', async () => {
   const f = fixture();
   await f.open();
   f.link.gesture = async (revision, gesture) => { f.gestures.push([revision, gesture]); throw new HttpError(409); };
   await f.lens.input('select');
   await settle();
   expect(f.requests).toHaveLength(3);
   expect(f.gestures).toEqual([[1, 'select']]);
   f.link.frame = async status => { f.requests.push(status); throw new HttpError(401); };
   await f.tick();
   await f.tick();
   expect(f.requests).toHaveLength(4);
   expect(f.events).toEqual(['start', 'expired']);
   expect(f.writes.at(-1)).toBeNull();
});

test('the reader spends the spare baselines on wide letters instead of clipping a long answer', () => {
   const lines = ['Ш'.repeat(36), 'Ж'.repeat(36), '界'.repeat(36), 'Короткий вывод.'];
   const { content } = layout({ ...frame, mode: 'read', title: 'Оригинал', lines, page: 5, pages: 12 });
   expect(content.split('\n').slice(1).join('')).toBe(lines.join(''));
   expect(content.startsWith('Оригинал  5/12')).toBe(true);
   expect(measureTextWrap(content, 560).height).toBeLessThanOrEqual(264);
});

test('Cyrillic, pagination, selection marks and surrogate pairs fit five rows without embedded breaks', () => {
   const value = layout({ ...frame, mode: 'list', title: 'Ж'.repeat(48), page: 2, pages: 9,
      lines: ['› А1 · Вопрос\nздесь', 'i'.repeat(34) + '𐍈ещё', 'третья', 'четвёртая', 'лишняя'] });
   expect(value.full).toBe(true);
   const [title, ...rows] = value.content.split('\n\n');
   expect(title).toMatch(/^Ж{1,30}…  2\/9$/);
   expect(getTextWidth(title!)).toBeLessThanOrEqual(560);
   expect(rows).toEqual(['› А1 · Вопрос здесь', 'i'.repeat(34) + '𐍈…', 'третья', 'четвёртая']);
   expect(layout(frame).content.endsWith('Запись\nА2 · Телефон')).toBe(true);
   expect(layout({ ...frame, mode: 'idle' }).content).toBe('');
});
