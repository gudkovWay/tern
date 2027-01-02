import { readFileSync } from 'node:fs';
import {
   AudioInputSource, DeviceConnectType, DeviceModel, DeviceStatus, evenHubEventFromJson, EventSourceType,
   OsEventTypeList as Event, StartUpPageCreateResult, validateEvenHubPageContainer,
   type CreateStartUpPageContainer, type EvenAppBridge, type RebuildPageContainer, type TextContainerUpgrade,
} from '@evenrealities/even_hub_sdk';
import { getTextWidth, measureTextWrap } from '@evenrealities/pretext';
import { expect, test } from 'bun:test';
import { battery, display, handleEvent, observe, toPageContainers, wear, type PollTimers } from '../src/even';
import {
   ACTIVE_POLL_MS, applyMirror, clampRow, FOCUS_CARD_INSET, FOCUS_CARD_WIDTH, IDLE_POLL_MS,
   Lens, layout, mirrorState, REVIEW_INSET, stripTofu, WIDTH,
   type Device, type MirrorElements, type Page,
} from '../src/lens';
import { HttpError, type AudioChunkPhase, type Frame, type Gesture, type GestureMeta, type InputSource, type Link, type Status } from '../src/protocol';
import { G2PttController } from '../src/ptt';

const worn: Device = { sn: 'g2', wear: 'worn', battery: 84, kind: 'glasses' };
const homeFrame: Frame = {
   revision: 1,
   mode: 'dashboard',
   screen: 'home',
   title: 'Tern',
   lines: [],
   focusCard: {
      status: 'ЖДЁТ',
      header: 'AGY · G2 · 4м',
      detail: '2 или 3 ряда?',
      hint: 'Свайп: выбор',
      sessionId: 'pane-1',
   },
   listItems: [
      { id: 'ayugram', label: 'AyuGram (2)', targetId: 'ayugram' },
      { id: 'delivery', label: 'Ozon', targetId: 'delivery' },
      { id: 'queue', label: 'Запросы Tern', targetId: 'queue' },
      { id: 'sessions', label: 'Сессии', targetId: 'sessions' },
      { id: 'carly', label: 'Carly', targetId: 'carly' },
   ],
   page: 1,
   pages: 1,
};

test('phone can change the inbox title and actions without a new plugin', () => {
   const page = layout({ ...homeFrame, protocol: 1, sectionTitle: 'Выбор',
      listItems: [{ id: 'q', targetId: 'queue', label: 'Согласовать' }] });
   expect(page.containers.some(c => c.content === 'Выбор')).toBe(true);
   expect(page.lists[0]?.items[0]?.targetId).toBe('queue');
   expect(page.lists[0]?.items[0]?.label).toBe('Согласовать');
   const empty = layout({ ...homeFrame, protocol: 1, listItems: [] });
   expect(empty.lists).toHaveLength(0);
});

// Only drain local promises; no host, radios, timers or network.
async function settle() {
   for (let i = 0; i < 12; i++) await Promise.resolve();
}

function fixture(initialFrame: Frame = homeFrame) {
   let time = 0;
   const writes: (Frame | null)[] = [];
   const requests: Status[] = [];
   const gestures: [number, Gesture, InputSource, number | null, GestureMeta | undefined][] = [];
   const events: string[] = [];
   const reports: { status: Status; fresh: boolean; frame: Frame | null; connected: boolean }[] = [];
   const page: Page = {
      async snapshot() { return worn; },
      async start() { events.push('start'); return true; },
      async show(value) { writes.push(value); return true; },
      exit() { events.push('dialog'); },
   };
   const link: Link = {
      async frame(status) { requests.push(status); return initialFrame; },
      async gesture(revision, gesture, source, index, meta) {
         gestures.push([revision, gesture, source, index, meta]);
         return { ok: true, status: 'applied' };
      },
   };
   const lens = new Lens(
      page,
      () => events.push('expired'),
      (status, fresh, frame, connected) => reports.push({ status, fresh, frame, connected }),
      () => time,
   );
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
   return { page, link, lens, writes, requests, gestures, events, reports, tick, open };
}

test('wear() accepts undefined isInCase/isCharging and extracts battery level', () => {
   const omitted = { sn: 'g2', connectType: DeviceConnectType.Connected, isWearing: true, batteryLevel: 84 } as DeviceStatus;
   expect(wear(omitted)).toBe('worn');
   expect(battery(omitted)).toBe(84);

   const inCase = { sn: 'g2', connectType: DeviceConnectType.Connected, isInCase: true, isWearing: true } as DeviceStatus;
   expect(wear(inCase)).toBe('case');
   expect(battery(inCase)).toBeNull();

   const charging = { sn: 'g2', connectType: DeviceConnectType.Connected, isCharging: true, isWearing: true } as DeviceStatus;
   expect(wear(charging)).toBe('charging');

   const off = { sn: 'g2', connectType: DeviceConnectType.Connected, isWearing: false } as DeviceStatus;
   expect(wear(off)).toBe('off');

   const noSensor = { sn: 'g2', connectType: DeviceConnectType.Connected } as DeviceStatus;
   expect(wear(noSensor)).toBe('off');
   expect(wear({ sn: 'g2', isWearing: true } as DeviceStatus)).toBe('unknown');

   const disconnected = new DeviceStatus({ sn: 'g2', connectType: DeviceConnectType.Disconnected, batteryLevel: 50 });
   expect(wear(disconnected)).toBe('disconnected');
});

test('battery() clamps and rounds floats and out-of-range values to integer 0..=100', () => {
   const mk = (batteryLevel?: number) =>
      ({ sn: 'g2', connectType: DeviceConnectType.Connected, batteryLevel }) as DeviceStatus;
   expect(battery(mk(84.6))).toBe(85);
   expect(battery(mk(84.4))).toBe(84);
   expect(battery(mk(-5.2))).toBe(0);
   const negZero = battery(mk(-0.1));
   expect(negZero).toBe(0);
   expect(Object.is(negZero, 0)).toBe(true);
   expect(battery(mk(105.7))).toBe(100);
   expect(battery(mk(100))).toBe(100);
   expect(battery(mk(0))).toBe(0);
   expect(battery(mk(Number.NaN))).toBeNull();
   expect(battery(mk(Number.POSITIVE_INFINITY))).toBeNull();
   expect(battery(mk(Number.NEGATIVE_INFINITY))).toBeNull();
   expect(battery(mk(undefined))).toBeNull();
});

test('no content or gestures until startup is acknowledged; transient startup failure recovers on subsequent ticks (M0.1)', async () => {
   const f = fixture();
   let startAttempts = 0;
   f.page.start = async () => {
      startAttempts++;
      f.events.push(startAttempts === 1 ? 'refused' : 'started');
      return startAttempts >= 2;
   };
   f.lens.connect(f.link);
   await settle();
   await f.lens.input('select');
   expect(f.requests.every(r => !r.ready && r.seen === 0)).toBe(true);
   expect(f.events).toEqual(['refused']);
   expect(f.gestures).toEqual([]);
   expect(f.writes).toEqual([]);

   // Next tick retries startup cleanly (no permanent attempted=true brick!) and mounts frame
   await f.tick();
   expect(f.events).toEqual(['refused', 'started']);
   expect(f.writes).toEqual([homeFrame]);
   expect(f.lens.stateFlags().mounted).toBe(true);
});

test('connected G2 projects and acknowledges content with SDK-default false; phone link tracked separately', async () => {
   const f = fixture();
   const starts: (Frame | null | undefined)[] = [];
   f.page.start = async frame => { starts.push(frame); return true; };
   const status = new DeviceStatus({ sn: 'g2', connectType: DeviceConnectType.Connected, batteryLevel: 100 });
   f.page.snapshot = async () => ({ ...worn, wear: wear(status) });
   await f.open();
   expect(starts).toEqual([null]);
   expect(f.reports.at(-1)).toMatchObject({ connected: true, fresh: true, frame: homeFrame, status: { wear: 'off', ready: true, seen: 1 } });
   expect(f.requests.at(-1)).toMatchObject({ wear: 'off', ready: true, seen: 1 });
   expect(f.writes).toEqual([homeFrame]);
   expect(f.lens.stateFlags().worn).toBe(false);
   await f.lens.input('select', 'glasses_r');
   expect(f.gestures).toHaveLength(1);
   f.link.frame = async () => { throw new Error('offline'); };
   await f.tick();
   expect(f.reports.at(-1)?.connected).toBe(false);
});

test('a wear event during initial identity lookup wins only for the same connected G2', async () => {
   for (const [sn, initialWear, expected] of [
      ['g2', 'off', 'worn'], ['ring', 'off', 'off'], ['g2', 'case', 'case'], ['g2', 'charging', 'charging'],
   ] as const) {
      const f = fixture();
      const initial = Promise.withResolvers<Device>();
      f.page.snapshot = () => initial.promise;
      f.lens.connect(f.link);
      f.lens.changed({ ...worn, sn });
      expect(f.events).toEqual([]);
      initial.resolve({ ...worn, wear: initialWear });
      await settle();
      expect(f.reports.at(-1)?.status.wear).toBe(expected);
      expect(f.writes).toEqual(initialWear === 'off' ? [homeFrame] : []);
      if (initialWear !== 'off') expect(f.events).toEqual([]);
   }
});

test('wear callbacks do not re-read a stale snapshot or blank an active Even page', async () => {
   const f = fixture();
   let snapshots = 0;
   f.page.snapshot = async () => { snapshots++; return { ...worn, wear: 'off' }; };
   let change!: (status: DeviceStatus) => void;
   const stop = observe({
      onEvenHubEvent() { return () => {}; },
      onDeviceStatusChanged(cb) { change = cb; return () => {}; },
   }, f.lens, new EventTarget(), new EventTarget());
   try {
      await f.open();
      const before = snapshots;
      const notify = (isWearing: boolean) => change(new DeviceStatus({
         sn: 'g2', connectType: DeviceConnectType.Connected, batteryLevel: 100, isWearing,
      }));
      notify(true);
      await settle();
      expect(snapshots).toBe(before);
      expect(f.writes).toEqual([homeFrame]);
      notify(false);
      await settle();
      expect(f.writes).toEqual([homeFrame]);
      await f.lens.input('select', 'glasses_r');
      expect(f.gestures).toHaveLength(1);
      expect(f.reports.at(-1)?.status).toMatchObject({ wear: 'off', ready: true, seen: 1 });
      f.lens.changed({ ...worn, wear: 'case' });
      await settle();
      expect(f.writes).toEqual([homeFrame, null]);
      await f.lens.input('select', 'glasses_r');
      expect(f.gestures).toHaveLength(1);
      expect(f.reports.at(-1)?.status.ready).toBe(false);
   } finally {
      stop();
   }
});

test('R1 ring DeviceStatus before initial getDeviceInfo() never cancels snapshot or corrupts G2 wear', async () => {
   const f = fixture();
   const initial = Promise.withResolvers<Device>();
   f.page.snapshot = () => initial.promise;
   f.lens.connect(f.link);
   await settle();
   f.lens.changed({ sn: 'r1-99', wear: 'off', battery: 91 });
   initial.resolve(worn);
   await settle();
   expect(f.events).toEqual(['start']);
   f.page.snapshot = async () => worn;
   await f.tick();
   expect(f.writes).toEqual([homeFrame]);
   expect(f.requests.at(-1)).toEqual({ wear: 'worn', ready: true, seen: 1, battery: 84, ring: false });
});

test('case never starts the display; a G2 callback defeats a late worn snapshot and another serial is ignored', async () => {
   const f = fixture();
   f.page.snapshot = async () => ({ ...worn, wear: 'case' });
   await f.open();
   const old = Promise.withResolvers<Device>();
   f.page.snapshot = () => old.promise;
   await f.tick();
   f.lens.changed({ ...worn, wear: 'charging' });
   f.lens.changed({ sn: 'ring', wear: 'worn', battery: 95 });
   old.resolve(worn);
   await settle();
   expect(f.events).toEqual([]);
   expect(f.writes).toEqual([]);
});

test('hiding the phone does not exit a live glasses page; leaving the plugin clears it', async () => {
   const f = fixture();
   const phone = Object.assign(new EventTarget(), { hidden: false });
   const page = new EventTarget();
   const stop = observe({
      onEvenHubEvent() { return () => {}; },
      onDeviceStatusChanged() { return () => {}; },
   }, f.lens, phone, page);
   try {
      await f.open();
      phone.hidden = true;
      phone.dispatchEvent(new globalThis.Event('visibilitychange'));
      await settle();
      expect(f.requests.at(-1)?.wear).toBe('worn');
      expect(f.writes).toEqual([homeFrame]);
      page.dispatchEvent(new globalThis.Event('pagehide'));
      await settle();
      expect(f.writes.at(-1)).toBeNull();
      expect(f.requests.at(-1)?.wear).toBe('background');
   } finally {
      stop();
   }
});

test('negative device event clears immediately, invalidates an outstanding frame and disables taps', async () => {
   const f = fixture();
   await f.open();
   expect(f.requests[0]).toEqual({ wear: 'unknown', ready: false, seen: 0, battery: null, ring: false });
   expect(f.writes).toEqual([homeFrame]);
   const late = Promise.withResolvers<Frame>();
   f.link.frame = () => late.promise;
   await f.tick();
   f.lens.changed({ ...worn, wear: 'disconnected', battery: null });
   late.resolve({ ...homeFrame, revision: 2 });
   await settle();
   await f.lens.input('select');
   expect(f.writes).toEqual([homeFrame, null]);
   expect(f.gestures).toEqual([]);
   expect(f.reports.at(-1)?.status.battery).toBeNull();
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
   expect(f.requests.filter(r => r.wear === 'background')).toEqual([
      { wear: 'background', ready: false, seen: 0, battery: 84, ring: false },
   ]);
   expect(f.writes).toEqual([homeFrame]);
   pending.resolve(true);
   await settle();
   expect(f.writes).toEqual([homeFrame, null]);
   f.lens.visible(true);
   await settle();
   expect(f.requests.at(-1)).toEqual({ wear: 'unknown', ready: false, seen: 0, battery: 84, ring: false });
   await f.tick();
   expect(f.writes).toEqual([homeFrame, null, homeFrame]);
});

test('rejected display update never advances seen; retry only from a fresh frame', async () => {
   const f = fixture();
   f.page.show = async value => { f.writes.push(value); return !value || f.writes.length > 1; };
   await f.open();
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(1);
   expect(f.writes).toEqual([homeFrame, null, homeFrame]);
});

test('late network response, replay and duplicate cannot roll back the acknowledged revision', async () => {
   const f = fixture();
   await f.open();
   const delayed = Promise.withResolvers<Frame>();
   f.link.frame = () => delayed.promise;
   await f.tick();
   const newer = { ...homeFrame, revision: 3 };
   f.link.frame = async () => newer;
   await f.tick();
   delayed.resolve({ ...homeFrame, revision: 2 });
   await f.tick();
   f.link.frame = async () => homeFrame;
   await f.tick();
   await f.lens.input('up');
   expect(f.writes).toEqual([homeFrame, newer]);
   expect(f.gestures.at(-1)?.slice(0, 4)).toEqual([3, 'up', 'unknown', null]);
});

for (const source of ['device', 'companion']) {
   test(`${source} silence for three periods blanks the lens and blocks gestures`, async () => {
      const f = fixture();
      await f.open();
      if (source === 'device') f.page.snapshot = () => new Promise(() => {});
      else f.link.frame = async () => { throw new Error('offline'); };
      await f.tick();
      await f.tick();
      expect(f.writes).toEqual([homeFrame]);
      await f.tick();
      await f.lens.input('down');
      expect(f.writes).toEqual([homeFrame, null]);
      expect(f.gestures).toEqual([]);
   });
}

test('double tap exits on home/idle and sends back on queue/call/telegram/review/pulse', async () => {
   const f = fixture();
   await f.open();
   // Root home: double tap opens system exit dialog
   await f.lens.input('double', 'glasses_r');
   expect(f.gestures.at(-1)?.slice(0, 4)).toEqual([1, 'exit', 'glasses_r', null]);
   expect(f.events).toEqual(['start', 'dialog']);

   let rev = 2;
   for (const [mode, screen, review] of [
      ['queue', 'queue', false],
      ['call', 'call', false],
      ['telegram', 'thread', false],
      ['telegram', 'review', true],
      ['pulse', 'pulse', false],
   ] as const) {
      f.link.frame = async () => ({ ...homeFrame, revision: rev, mode, screen, review });
      await f.tick();
      await f.lens.input('double', 'ring');
      expect(f.gestures.at(-1)?.slice(0, 4)).toEqual([rev, 'back', 'ring', null]);
      rev++;
   }
   // Must never have opened exit dialog on any non-root mode
   expect(f.events).toEqual(['start', 'dialog']);

   // Idle: double tap opens exit dialog again
   f.link.frame = async () => ({ ...homeFrame, revision: rev, mode: 'idle', screen: 'idle' });
   await f.tick();
   await f.lens.input('double', 'glasses_l');
   expect(f.gestures.at(-1)?.slice(0, 4)).toEqual([rev, 'exit', 'glasses_l', null]);
   expect(f.events).toEqual(['start', 'dialog', 'dialog']);
});

test('SDK routes R1 ring, temple sources, LONG_PRESS, text/list/menu events without phantom clicks', async () => {
   const threadFrame: Frame = {
      revision: 1,
      mode: 'telegram',
      screen: 'thread',
      title: 'AyuGram · Алекс',
      lines: ['Привет!'],
      page: 1,
      pages: 1,
   };
   const f = fixture(threadFrame);
   await f.open();
   async function send(type: string, jsonData: Record<string, unknown>) {
      handleEvent(evenHubEventFromJson({ type, jsonData }), f.lens, active => f.lens.visible(active));
      await settle();
   }

   // Ignored: text CLICK_EVENT and header containerID 1 on non-blank screen
   await send('textEvent', { containerID: 2, eventType: Event.CLICK_EVENT });
   await send('textEvent', { containerID: 1, eventType: Event.SCROLL_TOP_EVENT });
   expect(f.gestures).toEqual([]);

   // Capture containerID 2 scrolls
   await send('textEvent', { containerID: 2, eventType: Event.SCROLL_TOP_EVENT });
   await send('textEvent', { containerID: 2, eventType: Event.SCROLL_BOTTOM_EVENT });

   // System events with sources (including omitted zero CLICK_EVENT and R1 ring LONG_PRESS)
   await send('sysEvent', { eventSource: EventSourceType.TOUCH_EVENT_FROM_GLASSES_R });
   await send('sysEvent', { eventType: Event.LONG_PRESS_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_RING });
   await send('sysEvent', { eventType: Event.LONG_PRESS_RELEASE_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_RING });
   await send('sysEvent', { eventType: Event.CLICK_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_GLASSES_L });

   // List & Menu events with index
   await send('listEvent', { containerID: 6, eventType: Event.CLICK_EVENT, currentSelectItemIndex: 1 });
   await send('listEvent', { containerID: 6, eventType: Event.SCROLL_BOTTOM_EVENT, currentSelectItemIndex: 2 });
   await send('menuItemClickEvent', { itemID: 5 });

   expect(f.gestures.map(g => g.slice(0, 4))).toEqual([
      [1, 'up', 'unknown', null],
      [1, 'down', 'unknown', null],
      [1, 'select', 'glasses_r', null],
      [1, 'hold_start', 'ring', null],
      [1, 'hold_end', 'ring', null],
      [1, 'select', 'glasses_l', null],
      [1, 'select', 'unknown', 1],
      [1, 'down', 'unknown', 2],
      [1, 'menu', 'unknown', 5],
   ]);
   expect(f.gestures.at(-1)?.[4]?.menuItemId).toBe(5);

   // Ring detection persisted into next /frame status
   await f.tick();
   expect(f.requests.at(-1)?.ring).toBe(true);

   // System exit clears lens
   await send('sysEvent', { eventType: Event.SYSTEM_EXIT_EVENT });
   expect(f.writes.at(-1)).toBeNull();
   expect(f.requests.at(-1)).toEqual({ wear: 'background', ready: false, seen: 0, battery: 84, ring: true });
});

test('hold_end queued while hold_start POST is in-flight is never dropped and preserves holdId', async () => {
   const f = fixture();
   await f.open();
   const inFlight = Promise.withResolvers<void>();
   let calls = 0;
   f.link.gesture = async (revision, gesture, source, index, meta) => {
      f.gestures.push([revision, gesture, source, index, meta]);
      if (++calls === 1) await inFlight.promise;
      return { ok: true, status: 'applied' };
   };
   const startPromise = f.lens.input('hold_start', 'ring');
   await f.lens.input('hold_end', 'ring');
   expect(f.gestures.map(g => g.slice(0, 4))).toEqual([[1, 'hold_start', 'ring', null]]);
   inFlight.resolve();
   await startPromise;
   await settle();
   expect(f.gestures.map(g => g.slice(0, 4))).toEqual([
      [1, 'hold_start', 'ring', null],
      [1, 'hold_end', 'ring', null],
   ]);
   expect(f.gestures[0]![4]?.holdId).toBeTruthy();
   expect(f.gestures[1]![4]?.holdId).toBe(f.gestures[0]![4]?.holdId);
});

test('409 refreshes without blanking or replay; 401 revokes link and stops polling; disconnect clears lens', async () => {
   const f = fixture();
   await f.open();
   const nextFrame: Frame = { ...homeFrame, revision: 2, title: 'Tern · Обновлено' };
   f.link.frame = async status => { f.requests.push(status); return nextFrame; };
   f.link.gesture = async (revision, gesture, source, index, meta) => {
      f.gestures.push([revision, gesture, source, index, meta]);
      throw new HttpError(409);
   };
   const reqBefore = f.requests.length;
   await f.lens.input('select');
   await settle();
   expect(f.requests.length).toBeGreaterThan(reqBefore);
   expect(f.gestures.map(g => g.slice(0, 4))).toEqual([[1, 'select', 'unknown', null]]);
   expect(f.writes).toEqual([homeFrame, nextFrame]);
   expect(f.writes).not.toContain(null);

   f.link.frame = async status => { f.requests.push(status); throw new HttpError(401); };
   await f.tick();
   const after401 = f.requests.length;
   await f.tick();
   expect(f.requests.length).toBe(after401);
   expect(f.events).toEqual(['start', 'expired']);
   expect(f.writes.at(-1)).toBeNull();

   const f2 = fixture();
   await f2.open();
   expect(f2.writes).toEqual([homeFrame]);
   f2.lens.disconnect();
   await settle();
   expect(f2.writes).toEqual([homeFrame, null]);
   const before = f2.requests.length;
   await f2.tick();
   expect(f2.requests).toHaveLength(before);
});

test('adaptive idle backoff polls at 1000ms when worn/active, backs off to 5000ms when idle, and wakes immediately on onDeviceStatusChanged', async () => {
   const f = fixture();
   let statusHandler: ((status: DeviceStatus) => void) | null = null;
   const scheduled: { id: number; ms: number; fn: () => void; cancelled: boolean }[] = [];
   let nextId = 1;
   const timers: PollTimers = {
      setTimeout(fn, ms) {
         const entry = { id: nextId++, ms, fn, cancelled: false };
         scheduled.push(entry);
         return entry.id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimeout(id) {
         const entry = scheduled.find(e => e.id === (id as unknown as number));
         if (entry) entry.cancelled = true;
      },
   };
   const activeEntry = () => scheduled.findLast(e => !e.cancelled);

   const stop = observe({
      onEvenHubEvent() { return () => {}; },
      onDeviceStatusChanged(cb) { statusHandler = cb; return () => {}; },
   }, f.lens, new EventTarget(), new EventTarget(), timers);

   try {
      expect(f.lens.pollIntervalMs()).toBe(IDLE_POLL_MS);
      expect(activeEntry()?.ms).toBe(IDLE_POLL_MS);

      await f.open();
      expect(f.lens.pollIntervalMs()).toBe(ACTIVE_POLL_MS);
      expect(activeEntry()?.ms).toBe(ACTIVE_POLL_MS);

      f.page.snapshot = async () => ({ ...worn, wear: 'off' });
      await f.tick();
      expect(f.lens.pollIntervalMs()).toBe(ACTIVE_POLL_MS);
      expect(activeEntry()?.ms).toBe(ACTIVE_POLL_MS);
      for (const idleWear of ['case', 'charging', 'disconnected', 'unknown'] as const) {
         f.page.snapshot = async () => ({ ...worn, wear: idleWear });
         await f.tick();
         expect(f.lens.pollIntervalMs()).toBe(IDLE_POLL_MS);
         expect(activeEntry()?.ms).toBe(IDLE_POLL_MS);
      }

      f.page.snapshot = async () => worn;
      const requestsBeforeWake = f.requests.length;
      statusHandler!({ sn: 'g2', connectType: DeviceConnectType.Connected, isWearing: true, batteryLevel: 82 } as DeviceStatus);
      await settle();
      expect(f.lens.pollIntervalMs()).toBe(ACTIVE_POLL_MS);
      expect(activeEntry()?.ms).toBe(ACTIVE_POLL_MS);
      expect(f.requests.length).toBeGreaterThan(requestsBeforeWake);
      expect(f.requests.at(-1)?.wear).toBe('worn');
      expect(f.writes.at(-1)).toEqual(homeFrame);
   } finally {
      stop();
   }
   expect(activeEntry()).toBeUndefined();
});

test('display().show() retries a single failed textContainerUpgrade once before failing', async () => {
   let upgradeCalls = 0;
   let results: boolean[] = [false, true];
   const rebuilds: RebuildPageContainer[] = [];
   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer(page: RebuildPageContainer) { rebuilds.push(page); return true; },
      async textContainerUpgrade() {
         upgradeCalls++;
         return results.shift() ?? false;
      },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const page = display(bridge);
   expect(await page.start()).toBe(true);
   expect(await page.show(homeFrame)).toBe(true);
   expect(rebuilds).toHaveLength(1);

   // Same Home topology & list items, only focusCard text changed -> textContainerUpgrade with 1 retry!
   const updatedHome: Frame = {
      ...homeFrame,
      revision: 2,
      focusCard: { ...homeFrame.focusCard!, detail: 'Новый вопрос?' },
   };
   expect(await page.show(updatedHome)).toBe(true);
   expect(upgradeCalls).toBe(2);
   expect(rebuilds).toHaveLength(1);

   // Persistent failure (both attempts fail) returns false after retrying once
   results = [false, false];
   upgradeCalls = 0;
   expect(await page.show({
      ...homeFrame,
      revision: 3,
      focusCard: { ...homeFrame.focusCard!, detail: 'Ещё вопрос?' },
   })).toBe(false);
   expect(upgradeCalls).toBe(2);
   expect(rebuilds).toHaveLength(1);
});

test('Ring1 snapshot sets ring flag without claiming or wiping G2 wear/battery/sn (M0.1)', async () => {
   const f = fixture();
   // First establish worn G2 glasses
   await f.open();
   expect(f.requests.at(-1)?.wear).toBe('worn');
   expect(f.requests.at(-1)?.battery).toBe(84);

   // Subsequent snapshot returns DeviceModel.Ring1 -> MUST NOT wipe glasses wear, battery, or screen!
   f.page.snapshot = async () => ({ sn: 'r1-7', wear: 'off', battery: 90, kind: 'ring' });
   await f.tick();
   expect(f.reports.at(-1)?.status).toMatchObject({ ring: true, wear: 'worn', battery: 84 });
   await f.tick();
   expect(f.requests.at(-1)?.ring).toBe(true);
   expect(f.requests.at(-1)?.wear).toBe('worn');
   expect(f.requests.at(-1)?.battery).toBe(84);
   expect(f.writes).toEqual([homeFrame]);
});

test('display() detects Ring1 snapshot, validates SDK containers with menuObject, and uses zero-flicker upgrades within topology', async () => {
   const startups: CreateStartUpPageContainer[] = [];
   const rebuilds: RebuildPageContainer[] = [];
   const upgrades: TextContainerUpgrade[] = [];
   let deviceInfo: unknown = {
      model: DeviceModel.Ring1,
      sn: 'r1-42',
      status: new DeviceStatus({ sn: 'r1-42', connectType: DeviceConnectType.Connected, batteryLevel: 90 }),
   };
   const bridge = {
      async getDeviceInfo() { return deviceInfo; },
      async createStartUpPageContainer(p: CreateStartUpPageContainer) { startups.push(p); return StartUpPageCreateResult.success; },
      async rebuildPageContainer(page: RebuildPageContainer) { rebuilds.push(page); return true; },
      async textContainerUpgrade(up: TextContainerUpgrade) { upgrades.push(up); return true; },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const page = display(bridge);
   expect(await page.snapshot()).toEqual({ sn: 'r1-42', wear: 'off', battery: 90, kind: 'ring' });

   deviceInfo = {
      model: DeviceModel.G2,
      sn: 'g2-01',
      status: { sn: 'g2-01', connectType: DeviceConnectType.Connected, isWearing: true, batteryLevel: 77 },
   };
   expect(await page.snapshot()).toEqual({ sn: 'g2-01', wear: 'worn', battery: 77, kind: 'glasses' });

   // Startup registers menuObject (IDs 1..5)
   expect(await page.start()).toBe(true);
   expect(startups).toHaveLength(1);
   expect(startups[0]!.menuObject?.menuItems?.map(m => m.itemID)).toEqual([1, 2, 3, 4, 5]);
   expect(validateEvenHubPageContainer(startups[0]!).valid).toBe(true);

   // Home -> rebuilds exact 6 containers (1 image + 4 text + 1 list) + menuObject
   expect(await page.show(homeFrame)).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(rebuilds[0]!.containerTotalNum).toBe(6);
   expect(rebuilds[0]!.imageObject).toHaveLength(1);
   expect(rebuilds[0]!.textObject).toHaveLength(4);
   expect(rebuilds[0]!.listObject).toHaveLength(1);
   expect(rebuilds[0]!.menuObject?.menuItems?.map(m => m.itemID)).toEqual([1, 2, 3, 4, 5]);
   expect(validateEvenHubPageContainer(rebuilds[0]!).valid).toBe(true);

   // Same Home topology, only focusCard text changed -> zero-flicker textContainerUpgrade on container 3 only
   expect(await page.show({
      ...homeFrame,
      revision: 2,
      focusCard: { ...homeFrame.focusCard!, detail: 'Ответить сейчас?' },
   })).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(upgrades).toHaveLength(1);
   expect(upgrades[0]!.containerID).toBe(3);

   // Switch to Thread full-width (3 containers) -> rebuild
   const threadFrame: Frame = {
      revision: 3, mode: 'telegram', screen: 'thread', title: 'AyuGram · Алекс',
      lines: ['Привет, зайдёшь?'], footer: 'Удерж.: Ответ · 2×: Назад', page: 1, pages: 1,
   };
   expect(await page.show(threadFrame)).toBe(true);
   expect(rebuilds).toHaveLength(2);
   expect(rebuilds[1]!.containerTotalNum).toBe(3);
   expect(rebuilds[1]!.textObject![1]!.borderWidth).toBe(0);
   expect(validateEvenHubPageContainer(rebuilds[1]!).valid).toBe(true);

   // Switch to Review full-width -> mandatory distinct frame (borderWidth: 2, borderColor: 12, borderRadius: 8, paddingLength: 12)
   const reviewFrame: Frame = {
      revision: 4, mode: 'telegram', screen: 'review', review: true, title: 'Проверка · Алекс',
      lines: ['Да, буду через 10 минут'], page: 1, pages: 1,
   };
   expect(await page.show(reviewFrame)).toBe(true);
   expect(rebuilds).toHaveLength(3);
   const bodyProp = rebuilds[2]!.textObject![1]!;
   expect(bodyProp.xPosition).toBe(16);
   expect(bodyProp.yPosition).toBe(80);
   expect(bodyProp.width).toBe(544);
   expect(bodyProp.height).toBe(112);
   expect(bodyProp.borderWidth).toBe(2);
   expect(bodyProp.borderColor).toBe(12);
   expect(bodyProp.borderRadius).toBe(8);
   expect(bodyProp.paddingLength).toBe(12);
   expect(validateEvenHubPageContainer(rebuilds[2]!).valid).toBe(true);

   // Switch to Carly Call -> menuObject expands to IDs 1..7!
   const callFrame: Frame = {
      revision: 5, mode: 'call', screen: 'call', title: 'Carly · 00:12',
      lines: ['Слушаю…'], page: 1, pages: 1,
   };
   expect(await page.show(callFrame)).toBe(true);
   expect(rebuilds).toHaveLength(4);
   expect(rebuilds[3]!.menuObject?.menuItems?.map(m => m.itemID)).toEqual([1, 2, 3, 4, 5, 6, 7]);
   expect(validateEvenHubPageContainer(rebuilds[3]!).valid).toBe(true);

   // Pulse -> 2 lower-half containers
   expect(await page.show({ revision: 6, mode: 'pulse', title: '● ЗАПИСЬ', lines: ['А2 · Телефон'], page: 1, pages: 1 })).toBe(true);
   expect(rebuilds).toHaveLength(5);
   expect(rebuilds[4]!.containerTotalNum).toBe(2);
   expect(rebuilds[4]!.textObject![0]!.yPosition).toBe(126);
   expect(rebuilds[4]!.textObject![1]!.yPosition).toBe(176);
   expect(validateEvenHubPageContainer(rebuilds[4]!).valid).toBe(true);

   // Idle / null -> blank single container with menuObject
   expect(await page.show(null)).toBe(true);
   expect(rebuilds).toHaveLength(6);
   expect(rebuilds[5]!.containerTotalNum).toBe(1);
   expect(rebuilds[5]!.textObject![0]!.content).toBe('');
   expect(rebuilds[5]!.menuObject?.menuItems?.map(m => m.itemID)).toEqual([1, 2, 3, 4, 5]);
});

test('Astra v3 layout strips tofu/emoji/PUA before clamping Cyrillic and surrogate pairs inside 576x288', () => {
   expect(stripTofu('🔥 Привет\uFE0F\u200D\uE0A0 мир 🚀')).toBe('Привет мир');

   const home = layout({
      revision: 1,
      mode: 'dashboard',
      screen: 'home',
      title: 'Tern',
      lines: [],
      focusCard: {
         status: 'ЖДЁТ',
         header: '🔥 AGY · ' + 'Ж'.repeat(25),
         detail: 'i'.repeat(20) + '𐍈ещё\nстрока',
         hint: 'Hold · 2×: Обн.', // false hint must be sanitized to safe default!
      },
      listItems: [
         { id: 'ayugram', label: '💬 AyuGram (3)' },
         { id: 'ozon', label: '📦 Ozon' },
         { id: 'queue', label: 'Запросы Tern' },
      ],
      page: 1,
      pages: 1,
   });
   expect(home.topology).toBe('home');
   expect(home.images).toEqual([{ id: 1, name: 'terminal', x: 16, y: 26, w: 24, h: 24, asset: 'terminal' }]);
   expect(home.containers).toHaveLength(4);
   expect(home.lists).toHaveLength(1);
   expect(validateEvenHubPageContainer(toPageContainers(home)).valid).toBe(true);

   const focusSpec = home.containers.find(c => c.id === 3)!;
   expect(focusSpec).toMatchObject({
      x: 16, y: 76, w: FOCUS_CARD_WIDTH, h: 72,
      textColor: 4, borderWidth: 1, borderColor: 7, borderRadius: 7, paddingLength: 7,
   });
   for (const line of focusSpec.content.split('\n')) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(FOCUS_CARD_WIDTH - FOCUS_CARD_INSET);
   }
   const hintSpec = home.containers.find(c => c.id === 4)!;
   expect(hintSpec.content).toBe('Свайп: выбор');
   expect(home.lists[0]!.items[0]!.label).toBe('AyuGram (3)');
   expect(home.lists[0]!.items[1]!.label).toBe('Ozon');

   // Review body clamps inside 544 - 28 = 516px inset width and never duplicates page tag
   const reviewPane = layout({
      revision: 2,
      mode: 'telegram',
      screen: 'review',
      title: 'Проверка · Алекс  1/2',
      lines: ['Ж'.repeat(40), 'Вторая строка голосового ответа для подтверждения'],
      review: true,
      page: 1,
      pages: 2,
   });
   expect(reviewPane.topology).toBe('full');
   expect(reviewPane.review).toBe(true);
   expect(reviewPane.containers[0]!.content).toBe('Проверка · Алекс 1/2');
   for (const line of reviewPane.containers[1]!.content.split('\n')) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(WIDTH - REVIEW_INSET);
   }
   expect(clampRow('Алекс (3) · 2м', 296)).toBe('Алекс (3) · 2м');
   expect(validateEvenHubPageContainer(toPageContainers(reviewPane)).valid).toBe(true);
});

test('live lens mirror reflects Astra v3 Home, full-width bordered voice review, pulse, and idle cleanly', () => {
   const mkEls = (): MirrorElements => ({
      screen: { dataset: {} },
      hdr: { hidden: true, textContent: '' },
      body: { hidden: true },
      left: { textContent: '' },
      right: { hidden: true, textContent: '' },
      foot: { hidden: true, textContent: '' },
      empty: { hidden: false },
   });
   const els = mkEls();

   // Astra v3 Home Action Center
   const state = applyMirror(els, homeFrame);
   expect(state.active).toBe(true);
   expect(state.dual).toBe(true);
   expect(els.screen.dataset.screen).toBe('home');
   expect(els.screen.dataset.topology).toBe('home');
   expect(els.screen.dataset.review).toBe('false');
   expect(els.hdr.textContent).toBe('Tern · ЖДЁТ');
   expect(els.left.textContent).toContain('AGY · G2 · 4м');
   expect(els.left.textContent).not.toContain('USDT');
   expect(els.right.textContent).toContain('AyuGram (2)');
   expect(els.right.textContent).toContain('Ozon');
   expect(els.foot.textContent).toBe('Свайп: выбор');

   // Bordered voice review state on full-width pane (NEVER 2×: Отпр!)
   const reviewFrame: Frame = {
      revision: 11,
      mode: 'telegram',
      screen: 'review',
      title: 'Проверка · Алекс',
      lines: ['Буду через 10 минут, захвати кофе'],
      review: true,
      page: 1,
      pages: 1,
   };
   applyMirror(els, reviewFrame);
   expect(els.screen.dataset.screen).toBe('review');
   expect(els.screen.dataset.topology).toBe('full');
   expect(els.screen.dataset.review).toBe('true');
   expect(els.right.hidden).toBe(true);
   expect(els.left.textContent).toBe('Буду через 10 минут, захвати кофе');
   expect(els.foot.textContent).toContain('Черновик');
   expect(els.foot.textContent).not.toContain('2×: Отпр');

   // Pulse hides footer
   applyMirror(els, { revision: 12, mode: 'pulse', title: '● ЗАПИСЬ', lines: ['Говорите…'], page: 1, pages: 1 });
   expect(els.screen.dataset.mode).toBe('pulse');
   expect(els.foot.hidden).toBe(true);

   // Idle / null blanks mirror text for privacy
   expect(mirrorState(null).active).toBe(false);
   applyMirror(els, null);
   expect(els.screen.dataset.mode).toBe('idle');
   expect(els.screen.dataset.topology).toBe('blank');
   expect(els.empty.hidden).toBe(false);
   expect(els.hdr.textContent).toBe('');
});

test('Even Hub Home Widget layout.json and manifest.json satisfy Astra v3 geometry & 20..100px PNG limits', () => {
   const layoutJson = JSON.parse(readFileSync(new URL('../public/widget/layout.json', import.meta.url), 'utf8'));
   const manifestJson = JSON.parse(readFileSync(new URL('../public/widget/manifest.json', import.meta.url), 'utf8'));

   expect(manifestJson.layout).toBe('layout.json');
   expect(manifestJson.data.endpoint).toBe('http://127.0.0.1:47621/widget');
   expect(manifestJson.data.request.url).toBe('http://127.0.0.1:47621/widget');
   expect(manifestJson.data.request.body.binding.from).toBe('config.binding');
   expect(typeof manifestJson.defaultData.config.binding).toBe('string');
   expect(manifestJson.defaultData.config.binding.length).toBeGreaterThan(0);

   expect(layoutJson.card.containerTotalNum).toBe(7);
   expect(layoutJson.card.textObject).toHaveLength(3);
   expect(layoutJson.card.imageObject).toHaveLength(4);
   for (const box of [...layoutJson.card.textObject, ...layoutJson.card.imageObject]) {
      expect(box.xPosition + box.width).toBeLessThanOrEqual(352);
      expect(box.yPosition + box.height).toBeLessThanOrEqual(288);
   }
   for (const img of layoutJson.card.imageObject) {
      expect(img.width).toBeGreaterThanOrEqual(20);
      expect(img.width).toBeLessThanOrEqual(100);
      expect(img.height).toBeGreaterThanOrEqual(20);
      expect(img.height).toBeLessThanOrEqual(100);
   }

   expect(layoutJson.expanded.containerTotalNum).toBe(12);
   expect(layoutJson.expanded.textObject).toHaveLength(8);
   expect(layoutJson.expanded.imageObject).toHaveLength(4);
   for (const box of [...layoutJson.expanded.textObject, ...layoutJson.expanded.imageObject]) {
      expect(box.xPosition + box.width).toBeLessThanOrEqual(576);
      expect(box.yPosition + box.height).toBeLessThanOrEqual(288);
   }
   for (const img of layoutJson.expanded.imageObject) {
      expect(img.width).toBeGreaterThanOrEqual(20);
      expect(img.width).toBeLessThanOrEqual(100);
      expect(img.height).toBeGreaterThanOrEqual(20);
      expect(img.height).toBeLessThanOrEqual(100);
   }

   const byName = (arr: Array<{ containerName: string; width: number; height: number }>, name: string) =>
      arr.find(c => c.containerName === name)!;
   expect(measureTextWrap('ЖДЁТ: 2 или 3 ряда?\nAGY · Виджет G2 · 4м', byName(layoutJson.card.textObject, 'focus').width).height)
      .toBeLessThanOrEqual(56);
   expect(measureTextWrap('Learn: 3 к повтору\nГрадиентный спуск', byName(layoutJson.card.textObject, 'focus').width).height)
      .toBeLessThanOrEqual(56);
   expect(Object.keys(manifestJson.data.responseMap)).toHaveLength(14);
   expect(manifestJson.data.responseMap.focus).toBe('$.focus');
   expect(measureTextWrap('Аня (2) · 10:16\nТы уже дома?', byName(layoutJson.card.textObject, 'notice').width).height)
      .toBeLessThanOrEqual(56);
   expect(measureTextWrap('CDX 37%\nAGY 4%', byName(layoutJson.card.textObject, 'quota').width).height)
      .toBeLessThanOrEqual(56);
   expect(measureTextWrap('Команда (3) · 10:14\nИра: сборка готова', byName(layoutJson.expanded.textObject, 'notice2').width).height)
      .toBeLessThanOrEqual(56);
});

test('deferred BLE rebuild is not seen, traced as presented or used for targeting until rendered', async () => {
   const f = fixture();
   await f.open();
   let busy = true;
   f.page.show = async frame => {
      if (busy && frame) return 'deferred';
      f.writes.push(frame);
      return true;
   };
   const second: Frame = { ...homeFrame, screen: 'question', revision: 2 };
   f.link.frame = async status => { f.requests.push(status); return second; };
   await f.tick();
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(1);
   expect(f.lens.activeScreen()).toBe('home');
   expect(f.writes).toEqual([homeFrame]);
   busy = false;
   await f.tick();
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(2);
   expect(f.lens.activeScreen()).toBe('question');
   expect(f.writes).toEqual([homeFrame, second]);
});

test('a received or lost release is queried to completion without replaying the hold', async () => {
   for (const lost of [false, true]) {
      const session = 'c'.repeat(32);
      const f = fixture({ ...homeFrame, commands: { session, version: 2 }, interactionEpoch: 1 });
      const releases: string[] = [];
      const queries: string[] = [];
      f.link.gesture = async (_rev, action, _source, _index, meta) => {
         if (action !== 'hold_end') return { ok: true, status: 'applied' };
         releases.push(meta!.commandId!);
         if (lost) throw new Error('lost');
         return { ok: false, status: 'received' };
      };
      f.link.receipt = async (_session, commandId) => {
         queries.push(commandId);
         return { ok: true, status: 'applied' };
      };
      await f.open();
      await f.lens.input('hold_start', 'ring');
      await f.lens.input('hold_end', 'ring');
      await f.tick();
      await f.tick();
      expect(releases.length).toBe(1);
      expect(queries).toEqual(releases);
   }
});

test('lost command response is resolved by a read-only receipt, never another gesture', async () => {
   const session = 'a'.repeat(32);
   const f = fixture({ ...homeFrame, commands: { session, version: 2 }, interactionEpoch: 42 });
   let sent = 0;
   let id = '';
   const queries: string[] = [];
   f.link.gesture = async (_rev, _action, _source, _index, meta) => {
      sent++;
      expect(meta?.session).toBe(session);
      id = meta!.commandId!;
      throw new Error('response lost');
   };
   f.link.receipt = async (s, commandId) => {
      queries.push(`${s}/${commandId}`);
      return queries.length === 1 ? { ok: false, status: 'executing' } : { ok: true, status: 'applied' };
   };
   await f.open();
   await f.lens.input('select', 'ring', 0);
   await f.tick();
   await f.tick();
   await f.tick();
   expect(sent).toBe(1);
   expect(id.length).toBeGreaterThan(0);
   expect(queries).toEqual([`${session}/${id}`, `${session}/${id}`]);
});

test('newer frame revision arriving mid-write coalesces without blanking the lens', async () => {
   let currentFrame: Frame = { ...homeFrame, revision: 1 };
   const f = fixture(currentFrame);
   f.link.frame = async status => {
      f.requests.push(status);
      return currentFrame;
   };
   const firstWrite = Promise.withResolvers<boolean>();
   let calls = 0;
   f.page.show = async value => {
      f.writes.push(value);
      if (++calls === 1) return firstWrite.promise;
      return true;
   };
   await f.open();
   expect(f.writes).toHaveLength(1);

   currentFrame = { ...homeFrame, revision: 2, title: 'Rev 2' };
   await f.tick();
   currentFrame = { ...homeFrame, revision: 3, title: 'Rev 3' };
   await f.tick();

   firstWrite.resolve(true);
   await settle();
   expect(f.writes.map(w => w?.revision)).toEqual([1, 3]);
   expect(f.writes).not.toContain(null);
});

test('invalidate (wear lost or FRESH expiry) followed by bridge restart with new session and lower revision renders cleanly while same-session lower revision stays dropped', async () => {
   const s1 = '1'.repeat(32);
   const s2 = '2'.repeat(32);
   const s3 = '3'.repeat(32);
   let currentFrame: Frame = { ...homeFrame, commands: { session: s1, version: 2 }, revision: 5 };
   const f = fixture(currentFrame);
   f.link.frame = async status => {
      f.requests.push(status);
      return currentFrame;
   };
   await f.open();
   expect(f.writes.map(w => w?.revision)).toEqual([5]);

   // 1. Invalidate via wear lost (case) -> shown becomes null while lastSession stays s1 and highest stays 5.
   f.lens.changed({ ...worn, wear: 'case' });
   await settle();
   expect(f.writes.at(-1)).toBeNull();

   // Restore wear; same-session out-of-order lower revision (3 < 5) must still be dropped.
   currentFrame = { ...homeFrame, commands: { session: s1, version: 2 }, revision: 3 };
   f.lens.changed(worn);
   await settle();
   await f.tick();
   expect(f.writes.at(-1)).toBeNull();

   // Bridge restarts with new session s2 and lower revision 1 -> must reset highest and render cleanly!
   currentFrame = { ...homeFrame, commands: { session: s2, version: 2 }, revision: 1 };
   await f.tick();
   expect(f.writes.at(-1)?.commands?.session).toBe(s2);
   expect(f.writes.at(-1)?.revision).toBe(1);

   // Within s2, advance to rev 3 and confirm lower same-session rev 2 is still dropped.
   currentFrame = { ...homeFrame, commands: { session: s2, version: 2 }, revision: 3 };
   await f.tick();
   expect(f.writes.at(-1)?.revision).toBe(3);
   currentFrame = { ...homeFrame, commands: { session: s2, version: 2 }, revision: 2 };
   await f.tick();
   expect(f.writes.at(-1)?.revision).toBe(3);

   // 2. Invalidate via FRESH expiry (3 ticks of companion failure) then bridge restart with s3 rev 1.
   f.link.frame = async () => { throw new Error('offline'); };
   await f.tick();
   await f.tick();
   await f.tick();
   expect(f.writes.at(-1)).toBeNull();

   currentFrame = { ...homeFrame, commands: { session: s3, version: 2 }, revision: 1 };
   f.link.frame = async status => {
      f.requests.push(status);
      return currentFrame;
   };
   await f.tick();
   expect(f.writes.at(-1)?.commands?.session).toBe(s3);
   expect(f.writes.at(-1)?.revision).toBe(1);
});

test('cancelActiveHold tracks received or lost hold_end to terminal receipt via outstanding without replaying', async () => {
   for (const mode of ['received', 'lost', 'applied'] as const) {
      const session = 'd'.repeat(32);
      const f = fixture({ ...homeFrame, commands: { session, version: 2 }, interactionEpoch: 1 });
      const holdEnds: string[] = [];
      const queries: string[] = [];
      f.link.gesture = async (_rev, action, _source, _index, meta) => {
         if (action !== 'hold_end') return { ok: true, status: 'applied' };
         holdEnds.push(meta!.commandId!);
         if (mode === 'lost') throw new Error('lost');
         if (mode === 'received') return { ok: false, status: 'received' };
         return { ok: true, status: 'applied' };
      };
      f.link.receipt = async (s, commandId) => {
         expect(s).toBe(session);
         queries.push(commandId);
         return queries.length === 1
            ? { ok: false, status: 'executing' }
            : { ok: true, status: 'applied' };
      };
      await f.open();
      await f.lens.input('hold_start', 'ring');

      // Taking glasses off mid-hold invokes cancelActiveHold('wear_lost') while link remains active.
      f.lens.changed({ ...worn, wear: 'off' });
      await settle();

      await f.tick();
      await f.tick();
      await f.tick();
      expect(holdEnds).toHaveLength(1);
      if (mode === 'applied') {
         expect(queries).toEqual([]);
      } else {
         expect(queries).toEqual([holdEnds[0]!, holdEnds[0]!]);
      }
   }
});

test('double during active PTT on home cancels hold and closes G2 mic without calling page.exit() or sending exit', async () => {
   let time = 1000;
   const session = 'e'.repeat(32);
   const events: string[] = [];
   const audioControlCalls: [boolean, AudioInputSource | undefined][] = [];
   const audioPosts: { holdId: string; phase: AudioChunkPhase }[] = [];
   const gestures: [number, Gesture, GestureMeta | undefined][] = [];
   const bleStates: boolean[] = [];

   const bridge = {
      async audioControl(isOpen: boolean, source?: AudioInputSource) {
         audioControlCalls.push([isOpen, source]);
         return true;
      },
   } as Pick<EvenAppBridge, 'audioControl'>;
   const ptt = new G2PttController(
      bridge,
      { waitForIdle: async () => {}, setAudioActive: active => bleStates.push(active) },
      undefined,
      () => time,
   );

   let currentFrame: Frame = {
      ...homeFrame,
      commands: { session, version: 2 },
      interactionEpoch: 1,
      audioPolicy: { pttAllowed: true, carlyCallActive: false, sampleRate: 16000 },
   };
   const page: Page = {
      async snapshot() { return worn; },
      async start() { events.push('start'); return true; },
      async show() { return true; },
      exit() { events.push('dialog'); },
   };
   const link: Link = {
      async frame() { return currentFrame; },
      async gesture(rev, g, _src, _idx, meta) {
         gestures.push([rev, g, meta]);
         return g === 'hold_start' ? { ok: true, status: 'received' } : { ok: true, status: 'applied' };
      },
      async audio(holdId, phase) {
         audioPosts.push({ holdId, phase });
         return true;
      },
   };
   const lens = new Lens(page, () => {}, () => {}, () => time, { ptt });
   lens.connect(link);
   await settle();
   time += 1000;
   lens.tick();
   await settle();

   // 1. Active PTT on home: double must cancel hold, close G2 mic, stay in-app (NO page.exit(), NO 'exit' gesture).
   await lens.input('hold_start', 'ring');
   await settle();
   expect(ptt.isActive()).toBe(true);
   expect(audioControlCalls).toEqual([[true, AudioInputSource.Glasses]]);
   const homeHoldId = gestures[0]![2]?.holdId!;
   expect(homeHoldId.startsWith('ptt-')).toBe(true);

   await lens.input('double', 'ring');
   await settle();
   expect(events).toEqual(['start']); // page.exit() MUST NOT be called!
   expect(ptt.isActive()).toBe(false);
   expect(audioControlCalls).toEqual([[true, AudioInputSource.Glasses], [false, undefined]]);
   expect(bleStates).toEqual([true, false]);
   expect(audioPosts).toEqual([{ holdId: homeHoldId, phase: 'cancel' }]);
   expect(gestures.map(g => g[1])).toEqual(['hold_start', 'hold_end']);
   expect(gestures[1]![2]?.holdId).toBe(homeHoldId);

   // 2. Active Telegram PTT on review (when dictation frame rebuild is deferred):
   // double closes local G2 mic immediately and sends 'back' (for Rust TgReplyCancel, not exit or hold_end).
   gestures.length = 0;
   audioControlCalls.length = 0;
   audioPosts.length = 0;
   currentFrame = {
      ...homeFrame,
      revision: 2,
      interactionEpoch: 2,
      mode: 'telegram',
      screen: 'review',
      review: true,
      commands: { session, version: 2 },
      audioPolicy: { pttAllowed: true, carlyCallActive: false, sampleRate: 16000 },
   };
   time += 1000;
   lens.tick();
   await settle();

   await lens.input('hold_start', 'ring');
   await settle();
   expect(ptt.isActive()).toBe(true);
   const tgHoldId = gestures[0]![2]?.holdId!;

   await lens.input('double', 'ring');
   await settle();
   expect(events).toEqual(['start']);
   expect(ptt.isActive()).toBe(false);
   expect(audioControlCalls).toEqual([[true, AudioInputSource.Glasses], [false, undefined]]);
   expect(audioPosts).toEqual([{ holdId: tgHoldId, phase: 'cancel' }]);
   expect(gestures.map(g => g[1])).toEqual(['hold_start', 'back']);
});

test('cancelActiveHold preserves interactionEpoch and rev after shown is invalidated and never sends session without interactionEpoch', async () => {
   const session = 'f'.repeat(32);
   const frameWithEpoch: Frame = {
      ...homeFrame,
      revision: 4,
      interactionEpoch: 7,
      commands: { session, version: 2 },
   };
   const f = fixture(frameWithEpoch);
   const queries: string[] = [];
   f.link.gesture = async (rev, action, source, index, meta) => {
      f.gestures.push([rev, action, source, index, meta]);
      if (action === 'hold_end') return { ok: false, status: 'received' };
      return { ok: true, status: 'applied' };
   };
   f.link.receipt = async (s, commandId) => {
      expect(s).toBe(session);
      queries.push(commandId);
      return { ok: true, status: 'applied' };
   };
   await f.open();
   await f.lens.input('hold_start', 'ring');

   // Invalidate this.shown mid-hold via FRESH expiry (3 ticks of companion silence while still worn).
   f.link.frame = async () => { throw new Error('offline'); };
   await f.tick();
   await f.tick();
   await f.tick();
   expect(f.writes.at(-1)).toBeNull();

   // Trigger cancelActiveHold('wear_lost') while this.shown === null.
   f.lens.changed({ ...worn, wear: 'off' });
   await settle();
   const holdEnd = f.gestures.at(-1)!;
   expect(holdEnd[0]).toBe(4);
   expect(holdEnd[1]).toBe('hold_end');
   expect(holdEnd[4]?.session).toBe(session);
   expect(holdEnd[4]?.interactionEpoch).toBe(7);

   // Receipt still polls cleanly to terminal status.
   f.link.frame = async () => frameWithEpoch;
   await f.tick();
   expect(queries).toEqual([holdEnd[4]!.commandId!]);

   // Defense-in-depth: if interactionEpoch is absent, session MUST NOT be attached.
   const fNoEpoch = fixture({ ...homeFrame, revision: 2, commands: { session, version: 2 } });
   await fNoEpoch.open();
   await fNoEpoch.lens.input('hold_start', 'ring');
   fNoEpoch.lens.changed({ ...worn, wear: 'off' });
   await settle();
   const noEpochEnd = fNoEpoch.gestures.at(-1)!;
   expect(noEpochEnd[1]).toBe('hold_end');
   expect(noEpochEnd[4]?.interactionEpoch).toBeUndefined();
   expect(noEpochEnd[4]?.session).toBeUndefined();
});

test('double during active Telegram hold sends back (never hold_end) even while writing or acting is true', async () => {
   const session = '9'.repeat(32);

   // Case A: writing === true (e.g., thread -> dictation text upgrade in flight).
   {
      let time = 1000;
      const writeGate = Promise.withResolvers<boolean>();
      let writeCount = 0;
      let currentFrame: Frame = {
         ...homeFrame,
         revision: 1,
         interactionEpoch: 3,
         mode: 'telegram',
         screen: 'thread',
         focusId: 'thread:n1',
         commands: { session, version: 2 },
         audioPolicy: { pttAllowed: false, carlyCallActive: false },
      };
      const gestures: [number, Gesture, GestureMeta | undefined][] = [];
      const page: Page = {
         async snapshot() { return worn; },
         async start() { return true; },
         async show() { return ++writeCount === 2 ? writeGate.promise : true; },
         exit() { throw new Error('must not exit'); },
      };
      const link: Link = {
         async frame() { return currentFrame; },
         async gesture(rev, g, _src, _idx, meta) {
            gestures.push([rev, g, meta]);
            return { ok: true, status: 'applied' };
         },
      };
      const lens = new Lens(page, () => {}, () => {}, () => time);
      lens.connect(link);
      await settle();
      time += 1000;
      lens.tick();
      await settle();

      await lens.input('hold_start', 'ring');
      currentFrame = { ...currentFrame, revision: 2, interactionEpoch: 4, screen: 'dictation', focusId: 'dictation:n1' };
      time += 1000;
      lens.tick();
      await settle();
      expect(lens.stateFlags().writing).toBe(true);

      await lens.input('double', 'ring');
      await settle();
      expect(gestures.map(g => g[1])).toEqual(['hold_start', 'back']);
      expect(gestures[1]![2]?.session).toBe(session);
      expect(gestures[1]![2]?.interactionEpoch).toBe(3);

      writeGate.resolve(true);
      await settle();
      expect(gestures.map(g => g[1])).toEqual(['hold_start', 'back']);
   }

   // Case B: acting === true (hold_start POST still in flight on Telegram review with G2 PTT).
   {
      let time = 1000;
      const holdStartGate = Promise.withResolvers<void>();
      const audioControlCalls: [boolean, AudioInputSource | undefined][] = [];
      const audioPosts: { holdId: string; phase: AudioChunkPhase }[] = [];
      const gestures: [number, Gesture, GestureMeta | undefined][] = [];
      const bridge = {
         async audioControl(isOpen: boolean, source?: AudioInputSource) {
            audioControlCalls.push([isOpen, source]);
            return true;
         },
      } as Pick<EvenAppBridge, 'audioControl'>;
      const ptt = new G2PttController(
         bridge,
         { waitForIdle: async () => {}, setAudioActive() {} },
         undefined,
         () => time,
      );
      const reviewFrame: Frame = {
         ...homeFrame,
         revision: 5,
         interactionEpoch: 8,
         mode: 'telegram',
         screen: 'review',
         review: true,
         focusId: 'review:n1',
         commands: { session, version: 2 },
         audioPolicy: { pttAllowed: true, carlyCallActive: false, sampleRate: 16000 },
      };
      const page: Page = {
         async snapshot() { return worn; },
         async start() { return true; },
         async show() { return true; },
         exit() { throw new Error('must not exit'); },
      };
      const link: Link = {
         async frame() { return reviewFrame; },
         async gesture(rev, g, _src, _idx, meta) {
            gestures.push([rev, g, meta]);
            if (g === 'hold_start') {
               await holdStartGate.promise;
               return { ok: true, status: 'received' };
            }
            return { ok: true, status: 'applied' };
         },
         async audio(holdId, phase) {
            audioPosts.push({ holdId, phase });
            return true;
         },
      };
      const lens = new Lens(page, () => {}, () => {}, () => time, { ptt });
      lens.connect(link);
      await settle();
      time += 1000;
      lens.tick();
      await settle();

      const startPromise = lens.input('hold_start', 'ring');
      expect(lens.stateFlags().acting).toBe(true);

      // User double-taps while hold_start POST is still in flight -> must queue 'back' (never send hold_end).
      await lens.input('double', 'ring');
      expect(gestures.map(g => g[1])).toEqual(['hold_start']);

      holdStartGate.resolve();
      await startPromise;
      await settle();

      expect(gestures.map(g => g[1])).toEqual(['hold_start', 'back']);
      expect(gestures[1]![0]).toBe(5);
      expect(gestures[1]![2]?.session).toBe(session);
      expect(gestures[1]![2]?.interactionEpoch).toBe(8);
      expect(gestures[1]![2]?.targetId).toBe('review:n1');
      // G2 mic was never opened and /audio cancel was sent cleanly.
      expect(audioControlCalls).toEqual([]);
      expect(audioPosts).toEqual([{ holdId: gestures[0]![2]!.holdId!, phase: 'cancel' }]);
   }
});
