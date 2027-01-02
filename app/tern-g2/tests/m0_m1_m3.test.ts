import {
   AudioEvent, AudioInputSource, DeviceConnectType, EventSourceType, OsEventTypeList as Event,
   StartUpPageCreateResult, evenHubEventFromJson, validateEvenHubPageContainer,
   type CreateStartUpPageContainer, type DeviceStatus, type EvenAppBridge, type EvenHubEvent,
   type LaunchSource, type RebuildPageContainer,
} from '@evenrealities/even_hub_sdk';
import { expect, test } from 'bun:test';
import {
   createEventDedupState, display, handleEvent, observe, toPageContainers, type PollTimers,
} from '../src/even';
import { Lens, layout, type Device, type Page } from '../src/lens';
import { parseFrame, type AudioChunkPhase, type Frame, type Gesture, type GestureMeta, type InputSource, type Link, type Status } from '../src/protocol';
import { G2PttController, type PttTimers } from '../src/ptt';
import { exposeWindowTrace, TraceRingBuffer } from '../src/trace';

const worn: Device = { sn: 'g2', wear: 'worn', battery: 88, kind: 'glasses' };

const homeFrame: Frame = {
   revision: 1,
   interactionEpoch: 1,
   mode: 'dashboard',
   screen: 'home',
   title: 'Tern',
   lines: [],
   focusId: 'ayugram',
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
   audioPolicy: { pttAllowed: true, carlyCallActive: false, sampleRate: 16000 },
   page: 1,
   pages: 1,
};

async function settle() {
   for (let i = 0; i < 16; i++) await Promise.resolve();
}

function makeManualTimers() {
   let nextId = 1;
   const tasks: { id: number; ms: number; fn: () => void; cancelled: boolean }[] = [];
   const timers: PollTimers & PttTimers = {
      setTimeout(fn, ms) {
         const entry = { id: nextId++, ms, fn, cancelled: false };
         tasks.push(entry);
         return entry.id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimeout(id) {
         const entry = tasks.find(t => t.id === (id as unknown as number));
         if (entry) entry.cancelled = true;
      },
   };
   return {
      timers,
      tasks,
      active() { return tasks.filter(t => !t.cancelled); },
      fire(idx = 0) {
         const t = tasks.filter(x => !x.cancelled)[idx];
         if (!t) return false;
         t.cancelled = true;
         t.fn();
         return true;
      },
   };
}

// ============================================================================
// M0.1: FOREGROUND_ENTER / FOREGROUND_EXIT Polarity & Split State Flags
// ============================================================================

test('M0.1: FOREGROUND_ENTER sets osOverlayOpen without clearing page or stopping poll; FOREGROUND_EXIT refreshes immediately; only SYSTEM_EXIT tears down', async () => {
   let now = 0;
   const writes: (Frame | null)[] = [];
   const frameCalls: Status[] = [];
   const trace = new TraceRingBuffer(64, () => now);
   const timerCtl = makeManualTimers();
   let eventCb: ((e: EvenHubEvent) => void) | null = null;

   let currentFrame = homeFrame;
   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show(f) { writes.push(f); return true; },
      exit() {},
   };
   const link: Link = {
      async frame(s) { frameCalls.push(s); return currentFrame; },
      async gesture() { return { ok: true, status: 'applied' }; },
   };
   const lens = new Lens(page, () => {}, () => {}, () => now, { trace });
   const stop = observe(
      {
         onEvenHubEvent(cb) { eventCb = cb; return () => {}; },
         onDeviceStatusChanged() { return () => {}; },
      },
      lens,
      new EventTarget(),
      new EventTarget(),
      timerCtl.timers,
      trace,
   );

   try {
      lens.connect(link);
      await settle();
      now += 500;
      lens.tick();
      await settle();

      expect(writes).toEqual([homeFrame]);
      expect(lens.stateFlags()).toMatchObject({
         mounted: true, overlay: false, bg: false, worn: true, bridgeReady: true,
      });

      // FOREGROUND_ENTER_EVENT => Even OS Contextual Menu opened!
      // MUST set osOverlayOpen = true, MUST NOT clear lens, MUST NOT stop polling!
      eventCb!(evenHubEventFromJson({ type: 'sysEvent', jsonData: { eventType: Event.FOREGROUND_ENTER_EVENT } }));
      await settle();
      expect(lens.stateFlags()).toMatchObject({ mounted: true, overlay: true, bg: false, worn: true });
      expect(writes).toEqual([homeFrame]); // NOT cleared!
      expect(timerCtl.active().length).toBeGreaterThan(0); // Poll timer STILL running!

      // FOREGROUND_EXIT_EVENT => Even OS Contextual Menu closed!
      // MUST set osOverlayOpen = false and IMMEDIATELY refresh active frame!
      const pollsBeforeExit = frameCalls.length;
      currentFrame = { ...homeFrame, revision: 2, focusCard: { ...homeFrame.focusCard!, detail: 'После меню' } };
      eventCb!(evenHubEventFromJson({ type: 'sysEvent', jsonData: { eventType: Event.FOREGROUND_EXIT_EVENT } }));
      await settle();
      expect(lens.stateFlags()).toMatchObject({ mounted: true, overlay: false, bg: false, worn: true });
      expect(frameCalls.length).toBeGreaterThan(pollsBeforeExit);
      expect(writes.at(-1)?.revision).toBe(2);

      // Only SYSTEM_EXIT_EVENT / ABNORMAL_EXIT_EVENT set appBackground = true and clear lens!
      eventCb!(evenHubEventFromJson({ type: 'sysEvent', jsonData: { eventType: Event.ABNORMAL_EXIT_EVENT } }));
      await settle();
      expect(lens.stateFlags()).toMatchObject({ bg: true, overlay: false });
      expect(writes.at(-1)).toBeNull();
      expect(timerCtl.active()).toHaveLength(0);
   } finally {
      stop();
   }
});

// ============================================================================
// M0.1: 3-Step Protobuf Default-Zero Guard, Capture Allowlist & Dedup
// ============================================================================

test('M0.1: 3-step protobuf default-zero guard filters IMU, systemExitReasonCode, and service payloads while recovering omitted 0 tap & listIndex 0', async () => {
   let now = 100;
   const gestures: [number, Gesture, InputSource, number | null, GestureMeta | undefined][] = [];
   const trace = new TraceRingBuffer(64, () => now);
   const dedup = createEventDedupState();
   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show() { return true; },
      exit() {},
   };
   const link: Link = {
      async frame() { return homeFrame; },
      async gesture(rev, g, src, idx, meta) {
         gestures.push([rev, g, src, idx, meta]);
         return { ok: true, status: 'applied' };
      },
   };
   const lens = new Lens(page, () => {}, () => {}, () => now, { trace });
   lens.connect(link);
   await settle();
   now += 500;
   lens.tick();
   await settle();

   const dispatch = async (ev: EvenHubEvent) => {
      handleEvent(ev, lens, { overlay: o => lens.overlay(o), background: b => lens.visible(!b) }, { trace, dedup, now: () => now });
      await settle();
   };

   // Step 1: Service payloads with omitted eventType MUST NEVER become CLICK_EVENT!
   await dispatch(evenHubEventFromJson({ type: 'sysEvent', jsonData: { imuData: { x: 0.1, y: 0.2, z: 9.8 } } }));
   await dispatch(evenHubEventFromJson({ type: 'sysEvent', jsonData: { eventType: Event.IMU_DATA_REPORT, imuData: { x: 0, y: 0, z: 0 } } }));
   await dispatch(evenHubEventFromJson({ type: 'sysEvent', jsonData: { systemExitReasonCode: 2 } }));
   await dispatch(evenHubEventFromJson({ type: 'sysEvent', jsonData: { heartbeat: 1 } }));
   expect(gestures).toEqual([]);
   expect(trace.snapshot().filter(e => e.dropReason === 'imu_payload').length).toBeGreaterThanOrEqual(1);
   expect(trace.snapshot().some(e => e.dropReason === 'system_exit_reason_payload')).toBe(true);
   expect(trace.snapshot().some(e => e.dropReason === 'service_payload')).toBe(true);

   // Step 3: Clean listEvent with omitted eventType & omitted currentSelectItemIndex recovers CLICK_EVENT + index 0 + targetId!
   await dispatch(evenHubEventFromJson({ type: 'listEvent', jsonData: { containerID: 6, containerName: 'inbox' } }));
   expect(gestures).toHaveLength(1);
   expect(gestures[0]!.slice(0, 4)).toEqual([1, 'select', 'unknown', 0]);
   expect(gestures[0]![4]?.listIndex).toBe(0);
   expect(gestures[0]![4]?.targetId).toBe('ayugram');

   // Immediate companion generic sysEvent(CLICK) within 50ms dedup window is deduplicated!
   now += 10;
   await dispatch(evenHubEventFromJson({ type: 'sysEvent', jsonData: {} }));
   expect(gestures).toHaveLength(1);
   expect(trace.snapshot().some(e => e.dropReason === 'dedup_list_sys')).toBe(true);

   // Clean sysEvent after dedup window with omitted eventType recovers CLICK_EVENT (0)
   now += 100;
   await dispatch(evenHubEventFromJson({ type: 'sysEvent', jsonData: { eventSource: EventSourceType.TOUCH_EVENT_FROM_GLASSES_R } }));
   expect(gestures).toHaveLength(2);
   expect(gestures[1]!.slice(0, 4)).toEqual([1, 'select', 'glasses_r', null]);

   // Menu itemID 0 is rejected; IDs 1..7 pass menuItemId cleanly
   await dispatch(evenHubEventFromJson({ type: 'menuItemClickEvent', jsonData: { itemID: 0 } }));
   expect(gestures).toHaveLength(2);
   expect(trace.snapshot().some(e => e.dropReason === 'invalid_menu_id')).toBe(true);

   await dispatch(evenHubEventFromJson({ type: 'menuItemClickEvent', jsonData: { itemID: 7 } }));
   expect(gestures).toHaveLength(3);
   expect(gestures[2]![4]?.menuItemId).toBe(7);

   // Blank container id=1 name='tern' is in capture allowlist for scroll
   await dispatch(evenHubEventFromJson({ type: 'textEvent', jsonData: { containerID: 1, containerName: 'tern', eventType: Event.SCROLL_TOP_EVENT } }));
   expect(gestures).toHaveLength(4);
   expect(gestures[3]!.slice(0, 4)).toEqual([1, 'up', 'unknown', null]);
});

// ============================================================================
// M0.1: hold_end Protection Across writing === true AND acting === true + Disconnect Watchdog
// ============================================================================

test('M0.1: hold_end with holdId is NEVER lost while writing === true, acting === true, or revision/epoch changes, and cancels safely on disconnect', async () => {
   let now = 1000;
   const gestures: [number, Gesture, InputSource, number | null, GestureMeta | undefined][] = [];
   let currentFrame: Frame = homeFrame;
   const writeHold = Promise.withResolvers<boolean>();
   let writeCount = 0;

   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show() {
         writeCount++;
         if (writeCount === 2) return writeHold.promise; // Stall 2nd write (writing === true!)
         return true;
      },
      exit() {},
   };
   const link: Link = {
      async frame() { return currentFrame; },
      async gesture(rev, g, src, idx, meta) {
         gestures.push([rev, g, src, idx, meta]);
         return { ok: true, status: 'applied' };
      },
   };
   const lens = new Lens(page, () => {}, () => {}, () => now);
   lens.connect(link);
   await settle();
   now += 500;
   lens.tick();
   await settle();

   // Start hold on rev=1, epoch=1
   await lens.input('hold_start', 'ring');
   expect(gestures).toHaveLength(1);
   const holdId = gestures[0]![4]?.holdId;
   expect(holdId).toBeTruthy();

   // Trigger rev=2, epoch=2 which stalls in page.show() so lens.stateFlags().writing === true!
   currentFrame = { ...homeFrame, revision: 2, interactionEpoch: 2 };
   now += 500;
   lens.tick();
   await settle();
   expect(lens.stateFlags().writing).toBe(true);

   // Release hold while writing === true! MUST NOT be dropped and MUST preserve exact holdId!
   await lens.input('hold_end', 'ring');
   expect(gestures).toHaveLength(2);
   expect(gestures[1]![1]).toBe('hold_end');
   expect(gestures[1]![4]?.holdId).toBe(holdId);

   writeHold.resolve(true);
   await settle();

   // Now start a second hold and disconnect mid-hold -> watchdog/disconnect cancels cleanly with hold_end!
   await lens.input('hold_start', 'glasses_r');
   const holdId2 = gestures.at(-1)?.[4]?.holdId;
   expect(holdId2).toBeTruthy();
   lens.disconnect();
   await settle();
   expect(gestures.at(-1)?.[1]).toBe('hold_end');
   expect(gestures.at(-1)?.[4]?.holdId).toBe(holdId2);
});

// ============================================================================
// M0.1: Bounded PII-Free 1-Run Trace Ring Buffer & window.__ternG2Trace
// ============================================================================

test('M0.1: TraceRingBuffer is bounded, exposes window.__ternG2Trace, and redacts/forbids PII', () => {
   let t = 50;
   const trace = new TraceRingBuffer(3, () => (t += 10));
   const fakeWin: Record<string, unknown> = {};
   const handle = exposeWindowTrace(trace, fakeWin);
   expect(fakeWin.__ternG2Trace).toBe(handle);

   const baseFlags = { mounted: true, overlay: false, bg: false, worn: true, bridgeReady: true, writing: false, acting: false };
   // Attempt to put PII (spaces/Cyrillic chat title/secret phrase) into focusId -> redacted!
   trace.record({
      rawEnvelope: 'gesture',
      eventType: 'select',
      source: 'ring',
      cid: 6,
      stateFlags: baseFlags,
      commandId: 'cmd-1',
      screen: 'home',
      focusId: 'Секретный чат с мамой Bearer tok123',
      rev: 1,
      epoch: 1,
      resultStatus: 'applied',
      ackMs: 12,
      lensMs: 34,
   });
   trace.record({ rawEnvelope: 'frame', eventType: 'present', stateFlags: baseFlags, screen: 'home', focusId: 'ayugram', rev: 2, epoch: 1 });
   trace.record({ rawEnvelope: 'sys', eventType: 4, stateFlags: baseFlags, screen: 'home', rev: 2, epoch: 1 });
   trace.record({ rawEnvelope: 'sys', eventType: 5, stateFlags: baseFlags, screen: 'home', rev: 3, epoch: 1 });

   // Capacity = 3 evicts oldest entry cleanly
   expect(handle.count()).toBe(3);
   const snap = handle.snapshot();
   expect(snap.map(e => e.rev)).toEqual([2, 2, 3]);
   expect(snap[0]!.buildRev).toBeTruthy();
   expect(snap[0]!.sdkVer).toBe('0.0.16');
   expect(handle.exportJson()).not.toContain('Секретный');
   expect(handle.exportJson()).not.toContain('Bearer');

   // Verify redaction directly on a fresh entry
   const entry = trace.record({
      rawEnvelope: 'gesture',
      eventType: 'select',
      stateFlags: baseFlags,
      focusId: 'Private chat title with spaces',
   });
   expect(entry.focusId).toBe('redacted');
});

// ============================================================================
// M1.1: All 10 Astra v3 §5 Screens + onLaunchSource Active Call Check
// ============================================================================

test('M1.1: All Astra v3 §5 screens (Home, Queue, Sessions, Question, AyuGram, Thread, Dictation, Review, Delivery, Carly Call) produce SDK-valid layouts', () => {
   const screens: Frame[] = [
      homeFrame,
      {
         revision: 2, mode: 'queue', screen: 'queue', title: 'Запросы Tern',
         lines: [], listItems: [{ id: 'q1', label: 'AGY · G2 · 2 или 3 ряда?' }], page: 1, pages: 1,
      },
      {
         revision: 3, mode: 'queue', screen: 'sessions', title: 'Сессии',
         lines: [], sessions: [
            { id: 's1', harness: 'AGY', name: 'G2', title: 'G2', status: 'waiting', activity: 'Ждёт', state: 'ЖДЁТ', urgent: true, origin: 'owner' },
            { id: 's2', harness: 'OMP', name: 'peer', title: 'peer', status: 'waiting', activity: 'Скрыть', state: 'ЖДЁТ', urgent: true, origin: 'agent_spawned' },
         ], page: 1, pages: 1,
      },
      {
         revision: 4, mode: 'queue', screen: 'question', title: 'AGY · G2',
         lines: ['Сколько рядов оставить?'],
         listItems: [{ id: 'opt1', label: '2 ряда' }, { id: 'opt2', label: '3 ряда' }],
         page: 1, pages: 1,
      },
      {
         revision: 5, mode: 'telegram', screen: 'ayugram', title: 'AyuGram',
         lines: [], listItems: [{ id: 'c1', label: 'Аня (2) · 2м' }], page: 1, pages: 1,
      },
      {
         revision: 6, mode: 'telegram', screen: 'thread', title: 'AyuGram · Аня',
         lines: ['Ты уже дома?'], page: 1, pages: 1,
      },
      {
         revision: 7, mode: 'telegram', screen: 'dictation', title: 'Ответ для Аня',
         lines: ['Говорите…'], page: 1, pages: 1,
      },
      {
         revision: 8, mode: 'telegram', screen: 'review', review: true, title: 'Проверка · Аня',
         lines: ['Да, захожу через пять минут'], page: 1, pages: 1,
      },
      {
         revision: 9, mode: 'telegram', screen: 'delivery', title: 'Ozon Доставка',
         lines: ['Курьер будет через 4 мин', 'Код: 4821'], page: 1, pages: 1,
      },
      {
         revision: 10, mode: 'call', screen: 'call', title: 'Carly · 01:15',
         lines: ['Carly отвечает', 'Проверила G2'], page: 1, pages: 1,
      },
   ];

   for (const f of screens) {
      const spec = layout(f);
      const sdkPayload = toPageContainers(spec);
      expect(validateEvenHubPageContainer(sdkPayload)).toEqual({ valid: true });
      // Menu registered on every screen (5 items normally, 7 on active call)
      expect(sdkPayload.menuObject.menuItems?.length).toBe(f.screen === 'call' ? 7 : 5);
   }

   // Sessions screen excludes agent_spawned peer sessions!
   const sessLayout = layout(screens[2]!);
   expect(sessLayout.topology).toBe('list');
   expect(sessLayout.lists[0]!.items).toHaveLength(1);
   expect(sessLayout.lists[0]!.items[0]!.label).not.toContain('peer');

   // Full-width layouts have NO left panel (3 containers: hdr 16,24,544,28 + body 16,80,544,112 + foot 16,232,544,28)
   for (const idx of [5, 6, 7, 8, 9]) {
      const fullSpec = layout(screens[idx]!);
      expect(fullSpec.topology).toBe('full');
      expect(fullSpec.images).toHaveLength(0);
      expect(fullSpec.lists).toHaveLength(0);
      expect(fullSpec.containers.map(c => [c.id, c.x, c.y, c.w, c.h])).toEqual([
         [1, 16, 24, 544, 28],
         [2, 16, 80, 544, 112],
         [3, 16, 232, 544, 28],
      ]);
   }
});

test('M1.1: bridge.onLaunchSource + active Carly call opens Carly Call directly; otherwise Home', async () => {
   let now = 0;
   let launchCb: ((s: LaunchSource) => void) | null = null;
   const writes: (Frame | null)[] = [];
   const frameStatuses: Status[] = [];
   const activeCallHome: Frame = {
      ...homeFrame,
      screen: undefined as unknown as 'home',
      audioPolicy: { pttAllowed: false, carlyCallActive: true },
   };
   delete activeCallHome.screen;

   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show(f) { writes.push(f); return true; },
      exit() {},
   };
   const link: Link = {
      async frame(s) { frameStatuses.push(s); return activeCallHome; },
      async gesture() { return { ok: true, status: 'applied' }; },
   };
   const lens = new Lens(page, () => {}, () => {}, () => now);
   const stop = observe(
      {
         onEvenHubEvent() { return () => {}; },
         onDeviceStatusChanged() { return () => {}; },
         onLaunchSource(cb) { launchCb = cb; return () => {}; },
      },
      lens,
      new EventTarget(),
      new EventTarget(),
   );

   try {
      launchCb!('glassesMenu');
      expect(lens.getLaunchSource()).toBe('glassesMenu');
      lens.connect(link);
      await settle();
      now += 500;
      lens.tick();
      await settle();

      expect(frameStatuses.at(-1)?.launchSource).toBe('glassesMenu');
      expect(writes.at(-1)?.screen).toBe('call');
      expect(lens.activeScreen()).toBe('call');
   } finally {
      stop();
   }
});

// ============================================================================
// M3.1: G2 PTT Controller Lifecycle, BLE Mutex, Limits, Buffer Zeroing & Cold Start
// ============================================================================

test('M3.1: G2 PTT never calls audioControl(false) on cold start, waits for BLE idle, streams 16 kHz PCM, zeroes buffers, and enforces wear-off / silence / min-duration guards', async () => {
   let now = 1000;
   const audioControlCalls: [boolean, AudioInputSource | undefined][] = [];
   const audioPosts: { holdId: string; phase: AudioChunkPhase; bytes: number; rate: number }[] = [];
   const bleAudioStates: boolean[] = [];
   const idleGate = Promise.withResolvers<void>();
   const timerCtl = makeManualTimers();
   const trace = new TraceRingBuffer(64, () => now);

   const bridge = {
      async audioControl(isOpen: boolean, source?: AudioInputSource) {
         audioControlCalls.push([isOpen, source]);
         return true;
      },
   } as Pick<EvenAppBridge, 'audioControl'>;

   const ptt = new G2PttController(
      bridge,
      {
         waitForIdle: () => idleGate.promise,
         setAudioActive: active => bleAudioStates.push(active),
      },
      trace,
      () => now,
      timerCtl.timers,
   );

   const link: Link = {
      async frame() { return homeFrame; },
      async gesture() { return { ok: true }; },
      async audio(holdId, phase, pcm = new Uint8Array(0), rate = 16000) {
         audioPosts.push({ holdId, phase, bytes: pcm.byteLength, rate });
         return true;
      },
   };

   const makeCtx = (overrides: Partial<Parameters<G2PttController['canStart']>[0]> = {}) => ({
      worn: true,
      osOverlayOpen: false,
      appBackground: false,
      carlyCallActive: false,
      audioPolicy: { pttAllowed: true, carlyCallActive: false, sampleRate: 16000, maxDurationMs: 30000, silenceTimeoutMs: 8000 },
      screen: 'home',
      rev: 1,
      epoch: 1,
      stateFlags: { mounted: true, overlay: false, bg: false, worn: true, bridgeReady: true, writing: false, acting: false },
      link,
      ...overrides,
   });

   // Cold start: cancelling or stopping while mic was never opened MUST NEVER call audioControl(false)!
   await ptt.stop(makeCtx(), 'cold_stop');
   await ptt.cancel(makeCtx(), 'cold_cancel');
   expect(audioControlCalls).toEqual([]);

   // Gate checks: overlay, background, call active, unworn, or disallowed block start cleanly
   expect(await ptt.start('h-blocked-1', () => makeCtx({ osOverlayOpen: true }))).toBe(false);
   expect(await ptt.start('h-blocked-2', () => makeCtx({ carlyCallActive: true }))).toBe(false);
   expect(await ptt.start('h-blocked-3', () => makeCtx({ worn: false }))).toBe(false);
   expect(await ptt.start('h-blocked-4', () => makeCtx({ appBackground: true }))).toBe(false);
   expect(audioControlCalls).toEqual([]);

   // Valid start: acquires BLE mutex and WAITS for waitForIdle() before calling audioControl(true, Glasses)!
   const startPromise = ptt.start('hold-1', () => makeCtx());
   await settle();
   expect(bleAudioStates).toEqual([true]);
   expect(audioControlCalls).toEqual([]); // Still waiting on BLE idle!

   idleGate.resolve();
   expect(await startPromise).toBe(true);
   expect(audioControlCalls).toEqual([[true, AudioInputSource.Glasses]]);

   // Stream a loud PCM16LE speech chunk -> SDK buffer MUST be zeroed immediately!
   const pcm = new Uint8Array(640);
   const view = new DataView(pcm.buffer);
   for (let i = 0; i < 320; i++) view.setInt16(i * 2, 4000, true);
   const audioEv = new AudioEvent({ audioPcm: pcm, source: AudioInputSource.Glasses });
   now += 500;
   ptt.handleAudioEvent(audioEv, () => makeCtx());
   await settle();

   // Every byte of SDK-owned audioPcm was zeroed with fill(0)!
   expect(pcm.every(b => b === 0)).toBe(true);
   expect(audioPosts).toEqual([{ holdId: 'hold-1', phase: 'chunk', bytes: 640, rate: 16000 }]);

   // Normal release after 500ms (>= 200ms) sends X-Phase: end, closes mic with audioControl(false), releases BLE mutex
   await ptt.stop(makeCtx(), 'release');
   await settle();
   expect(audioControlCalls).toEqual([
      [true, AudioInputSource.Glasses],
      [false, undefined],
   ]);
   expect(bleAudioStates).toEqual([true, false]);
   expect(audioPosts.at(-1)).toEqual({ holdId: 'hold-1', phase: 'end', bytes: 0, rate: 16000 });

   // Short press (< 200ms) sends X-Phase: cancel instead of end!
   const ptt2 = new G2PttController(
      bridge,
      { waitForIdle: async () => {}, setAudioActive() {} },
      trace,
      () => now,
      timerCtl.timers,
   );
   audioPosts.length = 0;
   expect(await ptt2.start('hold-short', () => makeCtx())).toBe(true);
   now += 80; // < 200ms
   await ptt2.stop(makeCtx(), 'release');
   expect(audioPosts.at(-1)?.phase).toBe('cancel');

   // 8s silence guard cancels when no speech arrived
   audioPosts.length = 0;
   expect(await ptt2.start('hold-silent', () => makeCtx())).toBe(true);
   // Find the 8000ms silence timer and fire it
   const silenceTimer = timerCtl.active().find(t => t.ms === 8000);
   expect(silenceTimer).toBeDefined();
   silenceTimer!.cancelled = true;
   silenceTimer!.fn();
   await settle();
   expect(ptt2.isActive()).toBe(false);
   expect(audioPosts.at(-1)).toEqual({ holdId: 'hold-silent', phase: 'cancel', bytes: 0, rate: 16000 });
});

test('M3.1: display() BLE mutex suppresses heavy non-blank rebuilds during active PTT while wear-off clear always preempts', async () => {
   const startups: CreateStartUpPageContainer[] = [];
   const rebuilds: RebuildPageContainer[] = [];
   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer(p: CreateStartUpPageContainer) { startups.push(p); return StartUpPageCreateResult.success; },
      async rebuildPageContainer(p: RebuildPageContainer) { rebuilds.push(p); return true; },
      async textContainerUpgrade() { return true; },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const page = display(bridge);
   expect(await page.start()).toBe(true);
   expect(await page.show(homeFrame)).toBe(true);
   expect(rebuilds).toHaveLength(1);

   // Enable BLE audio mutex during PTT -> heavy topology switch is suppressed
   page.setAudioActive!(true);
   expect(await page.show({
      revision: 2, mode: 'telegram', screen: 'thread', title: 'Chat', lines: ['Msg'], page: 1, pages: 1,
   })).toBe('deferred');
   expect(rebuilds).toHaveLength(1);

   // Wear-off privacy clear ALWAYS preempts even during active PTT!
   expect(await page.show(null)).toBe(true);
   expect(rebuilds).toHaveLength(2);
   expect(rebuilds[1]!.textObject![0]!.content).toBe('');
});

// ============================================================================
// Cross-Layer Seam Fixes (Verifier #73: Tern prefix, ptt- holdId, recoveryHint, trace batch cap)
// ============================================================================

test('Seam fix #1: FocusCard.status starting with "Tern" is never double-prefixed as "Tern · Tern · ..."', () => {
   const prefixed = layout({
      ...homeFrame,
      focusCard: { status: 'Tern · ЖДЁТ', header: 'AGY · G2', detail: 'Готово?' },
   });
   expect(prefixed.containers.find(c => c.id === 2)!.content).toBe('Tern · ЖДЁТ');

   const bare = layout({
      ...homeFrame,
      focusCard: { status: 'БЛОК', header: 'OMP · build', detail: 'Права?' },
   });
   expect(bare.containers.find(c => c.id === 2)!.content).toBe('Tern · БЛОК');
});

test('Seam fix #2: hold_start prefixes holdId with "ptt-" when G2 PTT owns audio and "h-" otherwise', async () => {
   let now = 2000;
   const gestures: [Gesture, GestureMeta | undefined][] = [];
   const audioCalls: [boolean, AudioInputSource | undefined][] = [];
   const bridge = {
      async audioControl(isOpen: boolean, source?: AudioInputSource) {
         audioCalls.push([isOpen, source]);
         return true;
      },
   } as Pick<EvenAppBridge, 'audioControl'>;
   const ptt = new G2PttController(bridge, { waitForIdle: async () => {}, setAudioActive() {} }, undefined, () => now);
   let currentFrame: Frame = homeFrame; // audioPolicy.pttAllowed = true

   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show() { return true; },
      exit() {},
   };
   const link: Link = {
      async frame() { return currentFrame; },
      async gesture(_rev, g, _src, _idx, meta) {
         gestures.push([g, meta]);
         return { ok: true, status: 'applied' };
      },
      async audio() { return true; },
   };

   const lens = new Lens(page, () => {}, () => {}, () => now, { ptt });
   lens.connect(link);
   await settle();
   now += 500;
   lens.tick();
   await settle();

   // With pttAllowed = true -> holdId MUST start with "ptt-" on both hold_start and hold_end
   await lens.input('hold_start', 'ring');
   expect(gestures.at(-1)?.[0]).toBe('hold_start');
   const pttHoldId = gestures.at(-1)?.[1]?.holdId;
   expect(pttHoldId?.startsWith('ptt-')).toBe(true);
   await lens.input('hold_end', 'ring');
   expect(gestures.at(-1)?.[0]).toBe('hold_end');
   expect(gestures.at(-1)?.[1]?.holdId).toBe(pttHoldId);

   // With pttAllowed = false -> holdId MUST start with "h-"
   currentFrame = { ...homeFrame, revision: 2, audioPolicy: { pttAllowed: false } };
   now += 500;
   lens.tick();
   await settle();
   await lens.input('hold_start', 'ring');
   expect(gestures.at(-1)?.[1]?.holdId?.startsWith('h-')).toBe(true);
   await lens.input('hold_end', 'ring');
});

test('Seam fix #3a: recoveryHint on revision 0 idle frame renders brief banner and auto-recovers on next higher revision', async () => {
   let now = 1000;
   const writes: (Frame | null)[] = [];
   let currentFrame: Frame = { ...homeFrame, revision: 5 };
   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show(f) { writes.push(f); return true; },
      exit() {},
   };
   const link: Link = {
      async frame() { return currentFrame; },
      async gesture() { return { ok: true }; },
   };
   const lens = new Lens(page, () => {}, () => {}, () => now);
   lens.connect(link);
   await settle();
   now += 500;
   lens.tick();
   await settle();
   expect(writes.at(-1)?.revision).toBe(5);

   // Rust bridge DATA_FRESH expiry emits revision=0 idle with recoveryHint
   const recovery = parseFrame({
      revision: 0,
      mode: 'idle',
      screen: 'idle',
      title: '',
      lines: [],
      page: 1,
      pages: 1,
      recoveryHint: 'Восстанавливаю связь',
   });
   expect(recovery.recoveryHint).toBe('Восстанавливаю связь');
   const recLayout = layout(recovery);
   expect(recLayout.topology).toBe('pulse');
   expect(recLayout.containers[1]!.content).toBe('Восстанавливаю связь');
   expect(validateEvenHubPageContainer(toPageContainers(recLayout))).toEqual({ valid: true });

   currentFrame = recovery;
   now += 500;
   lens.tick();
   await settle();
   expect(writes.at(-1)?.recoveryHint).toBe('Восстанавливаю связь');

   // Auto-recovers cleanly when next real revision >= 5 arrives (without forcing re-pair!)
   currentFrame = { ...homeFrame, revision: 6 };
   now += 500;
   lens.tick();
   await settle();
   expect(writes.at(-1)?.revision).toBe(6);
   expect(writes.at(-1)?.recoveryHint).toBeUndefined();
});

test('Seam fix #3b: TraceRingBuffer.pendingFlush caps batch count & JSON bytes strictly under Rust MAX_BODY=8192', () => {
   let t = 1;
   const trace = new TraceRingBuffer(256, () => (t += 1));
   const flags = { mounted: true, overlay: false, bg: false, worn: true, bridgeReady: true, writing: false, acting: false };
   for (let i = 0; i < 60; i++) {
      trace.record({
         rawEnvelope: 'gesture',
         eventType: 'select',
         source: 'ring',
         cid: 6,
         stateFlags: flags,
         commandId: `cmd-${i}`,
         screen: 'home',
         focusId: 'ayugram',
         rev: i,
         epoch: 1,
         resultStatus: 'applied',
         ackMs: 12,
         lensMs: 25,
      });
   }

   let totalFlushed = 0;
   let batches = 0;
   while (true) {
      const batch = trace.pendingFlush();
      if (batch.length === 0) break;
      batches++;
      totalFlushed += batch.length;
      expect(batch.length).toBeLessThanOrEqual(16);
      const wireBytes = new TextEncoder().encode(JSON.stringify({ entries: batch })).byteLength;
      expect(wireBytes).toBeLessThan(8192);
   }
   expect(totalFlushed).toBe(60);
   expect(batches).toBeGreaterThanOrEqual(4);
});
