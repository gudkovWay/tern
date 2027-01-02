import {
   EventSourceType, OsEventTypeList as Event, StartUpPageCreateResult,
   evenHubEventFromJson, validateEvenHubPageContainer,
   type EvenAppBridge, type RebuildPageContainer, type TextContainerUpgrade,
} from '@evenrealities/even_hub_sdk';
import { getTextWidth, measureTextWrap } from '@evenrealities/pretext';
import { expect, test } from 'bun:test';
import { HUD_HEIGHT, HUD_WIDTH, PALETTE, renderHudFrame, type HudCanvas2D } from '../src/canvas_hud';
import { createEventDedupState, display, handleEvent, toPageContainers } from '../src/even';
import {
   applyCanvasMirror, applyMirror, Lens, layout, MAX_ROWS, mirrorState, resolveMenuItems,
   resolveScreen, REVIEW_INSET, stripTofu, WIDTH,
   type CanvasMirrorElements, type Device, type MirrorElements, type Page,
} from '../src/lens';
import {
   HttpError, parseFrame, type Frame, type Gesture, type GestureMeta, type InputSource,
   type Link, type MenuItemSpec, type Status,
} from '../src/protocol';
import { BUILD_REV, TraceRingBuffer } from '../src/trace';

const SESSION = 'f'.repeat(32);
const worn: Device = { sn: 'g2', wear: 'worn', battery: 90, kind: 'glasses' };

const LEARN_MENU_ITEMS: MenuItemSpec[] = [
   { id: 1, name: 'Домой' },
   { id: 2, name: 'Запросы' },
   { id: 3, name: 'Сессии' },
   { id: 4, name: 'Уведомления' },
   { id: 5, name: 'Carly' },
   { id: 6, name: 'Учёба' },
];

const GRADE_CHOICES = [
   { id: 'good', label: 'Помню', targetId: 'learn:grade:c1:good' },
   { id: 'hard', label: 'Трудно', targetId: 'learn:grade:c1:hard' },
   { id: 'again', label: 'Снова', targetId: 'learn:grade:c1:again' },
   { id: 'unclear', label: 'Неясно', targetId: 'learn:grade:c1:unclear' },
];

type DrawOp =
   | { op: 'fillRect'; x: number; y: number; w: number; h: number; fill: string }
   | { op: 'fillText'; text: string; x: number; y: number; fill: string; font: string; align: CanvasTextAlign }
   | { op: 'stroke'; stroke: string; lineWidth: number }
   | { op: 'fill'; fill: string };

function createRecordingCtx() {
   const ops: DrawOp[] = [];
   const ctx: HudCanvas2D = {
      fillStyle: '#000000',
      strokeStyle: '#000000',
      lineWidth: 1,
      font: '600 16px sans-serif',
      textAlign: 'left',
      textBaseline: 'top',
      save() {},
      restore() {},
      beginPath() {},
      moveTo() {},
      lineTo() {},
      quadraticCurveTo() {},
      closePath() {},
      arc() {},
      fill() {
         ops.push({ op: 'fill', fill: String(ctx.fillStyle) });
      },
      stroke() {
         ops.push({ op: 'stroke', stroke: String(ctx.strokeStyle), lineWidth: ctx.lineWidth });
      },
      fillRect(x, y, w, h) {
         ops.push({ op: 'fillRect', x, y, w, h, fill: String(ctx.fillStyle) });
      },
      fillText(text, x, y) {
         ops.push({
            op: 'fillText',
            text,
            x,
            y,
            fill: String(ctx.fillStyle),
            font: ctx.font,
            align: ctx.textAlign,
         });
      },
      measureText(text) {
         return { width: Array.from(text).length * 9 } as TextMetrics;
      },
   };
   return { ctx, ops };
}

async function settle() {
   for (let i = 0; i < 16; i++) await Promise.resolve();
}

test('protocol validation accepts screen: "learn" (with mode "learn" or "dashboard") and rejects unknown screens/modes/menu IDs', () => {
   expect(BUILD_REV).toBe('0.1.10');

   const prompt = parseFrame({
      protocol: 1,
      commands: { version: 2, session: SESSION },
      revision: 10,
      interactionEpoch: 3,
      mode: 'learn',
      screen: 'learn',
      title: 'Учёба · L2',
      lines: ['Как FSRS-6 обновляет стабильность S?'],
      footer: '1×: Ответ · 2×: Назад',
      review: false,
      focusId: 'learn:card:c1',
      primaryAction: 'reveal',
      menuItems: LEARN_MENU_ITEMS,
      page: 1,
      pages: 6,
   });
   expect(prompt.mode).toBe('learn');
   expect(prompt.screen).toBe('learn');
   expect(prompt.interactionEpoch).toBe(3);
   expect(prompt.menuItems?.at(-1)).toEqual({ id: 6, name: 'Учёба' });

   // Compatible with mode: 'dashboard' + screen: 'learn' and hud.kind: 'learn'
   const dashLearn = parseFrame({
      revision: 11,
      interactionEpoch: 4,
      mode: 'dashboard',
      screen: 'learn',
      title: 'Учёба · Оценка',
      lines: ['Оцени, как вспомнил ответ'],
      listItems: GRADE_CHOICES,
      footer: '1×: Оценить · 2×: Назад',
      page: 1,
      pages: 1,
      hud: {
         kind: 'learn',
         date: 'СБ 02 ЯНВ',
         time: '12:00',
         battery: 90,
         unreadTotal: 0,
         weekPct: null,
         limitsSub: '',
         ompCount: 0,
         agyCount: 0,
         waitingCount: 0,
         rtt: 'OK',
         online: true,
         sessions: [],
         chats: [],
         selectedChat: 0,
         delivery: null,
      },
   });
   expect(dashLearn.screen).toBe('learn');
   expect(dashLearn.hud?.kind).toBe('learn');
   expect(dashLearn.listItems).toHaveLength(4);

   // Rejects unknown screen, unknown mode, menu id 0, and menu id > 7
   expect(() => parseFrame({
      revision: 12, mode: 'learn', screen: 'flashcards', title: 'Bad', lines: [], page: 1, pages: 1,
   })).toThrow('frame');
   expect(() => parseFrame({
      revision: 12, mode: 'study', screen: 'learn', title: 'Bad', lines: [], page: 1, pages: 1,
   })).toThrow('frame');
   expect(() => parseFrame({
      revision: 12, mode: 'learn', screen: 'learn', title: 'Bad', lines: [], page: 1, pages: 1,
      menuItems: [{ id: 0, name: 'Запрещено' }],
   })).toThrow('frame');
   expect(() => parseFrame({
      revision: 12, mode: 'learn', screen: 'learn', title: 'Bad', lines: [], page: 1, pages: 1,
      menuItems: [{ id: 8, name: 'Лишний' }],
   })).toThrow('frame');
});

test('lens.layout renders learn prompt (no auto-fabricated listItems!), bordered reveal, and 4-choice grade ListContainer', () => {
   // 1. Card Prompt: even with list-like lines (`› ...`) and omitted protocol, NEVER auto-fabricates listItems!
   const promptFrame: Frame = {
      revision: 1,
      interactionEpoch: 1,
      mode: 'learn',
      screen: 'learn',
      title: '🧠 Учёба · Байес\uE0A0',
      lines: [
         '› Формула P(A|B) = ?',
         '🔥 Что в числителе и знаменателе? ' + 'Ж'.repeat(30),
         'Строка 3 с эмодзи 🚀',
         'Строка 4 — последняя допустимая',
         'Строка 5 — должна быть обрезана MAX_ROWS=4',
      ],
      footer: '1×: Ответ · 2×: Назад',
      review: false,
      menuItems: LEARN_MENU_ITEMS,
      page: 1,
      pages: 6,
   };
   const promptSpec = layout(promptFrame);
   expect(promptSpec.topology).toBe('full');
   expect(promptSpec.screen).toBe('learn');
   expect(promptSpec.review).toBe(false);
   expect(promptSpec.images).toEqual([]);
   expect(promptSpec.lists).toEqual([]);
   expect(promptSpec.containers.map(c => c.name)).toEqual(['hdr', 'body', 'foot']);
   expect(promptSpec.containers[0]!.content).toBe('Учёба · Байес  1/6');
   expect(promptSpec.containers[1]!.borderWidth).toBe(0);
   const promptBodyLines = promptSpec.containers[1]!.content.split('\n');
   expect(promptBodyLines).toHaveLength(MAX_ROWS);
   expect(promptBodyLines.join('\n')).not.toContain('Строка 5');
   expect(promptBodyLines.join('\n')).not.toMatch(/🧠|🔥|🚀|\uE0A0/);
   for (const line of promptBodyLines) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(WIDTH);
      expect(measureTextWrap(line, WIDTH).lineCount).toBeLessThanOrEqual(1);
   }
   expect(promptSpec.containers[2]!.content).toBe('1×: Ответ · 2×: Назад');
   expect(promptSpec.menuItems.map(m => m.id)).toEqual([1, 2, 3, 4, 5, 6]);
   expect(validateEvenHubPageContainer(toPageContainers(promptSpec))).toEqual({ valid: true });

   // 2. Card Reveal (review: true, empty listItems): full topology with bordered reveal box & inset width
   const revealFrame: Frame = {
      revision: 2,
      interactionEpoch: 2,
      mode: 'learn',
      screen: 'learn',
      title: 'Ответ · Байес',
      lines: [
         'P(A|B) = P(B|A) * P(A) / P(B)',
         'Апостериорная ∝ правдоподобие × априор',
         'Нормировка по всем гипотезам ' + 'Ж'.repeat(28),
         'Четвёртая строка ответа',
         'Пятая строка не должна попасть',
      ],
      listItems: [],
      review: true,
      page: 1,
      pages: 1,
   };
   const revealSpec = layout(revealFrame);
   expect(revealSpec.topology).toBe('full');
   expect(revealSpec.screen).toBe('learn');
   expect(revealSpec.review).toBe(true);
   expect(revealSpec.images).toEqual([]);
   expect(revealSpec.lists).toEqual([]);
   const revealBody = revealSpec.containers[1]!;
   expect(revealBody).toMatchObject({
      border: true,
      borderWidth: 2,
      borderColor: 12,
      borderRadius: 8,
      paddingLength: 12,
   });
   const revealLines = revealBody.content.split('\n');
   expect(revealLines).toHaveLength(MAX_ROWS);
   for (const line of revealLines) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(WIDTH - REVIEW_INSET);
   }
   expect(revealSpec.containers[2]!.content).toBe('1×: Оценить · 2×: Назад');
   expect(validateEvenHubPageContainer(toPageContainers(revealSpec))).toEqual({ valid: true });

   // Even if screen is omitted and only mode: 'learn' + review: true is sent, resolveScreen keeps 'learn' (never voice 'review'!)
   const modeOnlyReveal: Frame = { ...revealFrame };
   delete modeOnlyReveal.screen;
   expect(resolveScreen(modeOnlyReveal)).toBe('learn');

   // 3. Grade / Multiple-Choice (non-empty listItems): question topology with max 2 prompt lines + native ListContainer
   const gradeFrame: Frame = {
      revision: 3,
      interactionEpoch: 3,
      mode: 'learn',
      screen: 'learn',
      title: 'Оценка · Байес',
      lines: [
         '🎯 Как хорошо вспомнил правило?',
         'Вторая строка подсказки ' + 'Ж'.repeat(30),
         'Третья строка должна быть обрезана (max 2)',
      ],
      listItems: [
         { id: 'good', label: '✅ Помню', targetId: 'learn:grade:c1:good' },
         { id: 'hard', label: '🟡 Трудно', targetId: 'learn:grade:c1:hard' },
         { id: 'again', label: '🔁 Снова', targetId: 'learn:grade:c1:again' },
         { id: 'unclear', label: '❓ Неясно\uE0B0', targetId: 'learn:grade:c1:unclear' },
      ],
      focusId: 'learn:grade:c1:good',
      menuItems: LEARN_MENU_ITEMS,
      page: 1,
      pages: 1,
   };
   const gradeSpec = layout(gradeFrame);
   expect(gradeSpec.topology).toBe('question');
   expect(gradeSpec.screen).toBe('learn');
   expect(gradeSpec.review).toBe(false);
   expect(gradeSpec.images).toEqual([]);
   expect(gradeSpec.containers.map(c => [c.id, c.name])).toEqual([[1, 'hdr'], [2, 'prompt'], [4, 'foot']]);
   const gradePromptLines = gradeSpec.containers[1]!.content.split('\n');
   expect(gradePromptLines).toHaveLength(2);
   expect(gradePromptLines.join('\n')).not.toContain('Третья строка');
   expect(gradePromptLines.join('\n')).not.toMatch(/🎯/);
   for (const line of gradePromptLines) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(WIDTH);
   }
   expect(gradeSpec.lists).toHaveLength(1);
   expect(gradeSpec.lists[0]).toMatchObject({ id: 3, name: 'options', capture: true, selectBorder: true });
   expect(gradeSpec.lists[0]!.items).toEqual([
      { id: 'good', label: 'Помню', targetId: 'learn:grade:c1:good' },
      { id: 'hard', label: 'Трудно', targetId: 'learn:grade:c1:hard' },
      { id: 'again', label: 'Снова', targetId: 'learn:grade:c1:again' },
      { id: 'unclear', label: 'Неясно', targetId: 'learn:grade:c1:unclear' },
   ]);
   expect(validateEvenHubPageContainer(toPageContainers(gradeSpec))).toEqual({ valid: true });

   // Mirror state reflects both learn topologies cleanly
   expect(mirrorState(promptFrame)).toMatchObject({ active: true, screen: 'learn', topology: 'full', review: false, listItems: [] });
   expect(mirrorState(revealFrame)).toMatchObject({ active: true, screen: 'learn', topology: 'full', review: true, listItems: [] });
   expect(mirrorState(gradeFrame)).toMatchObject({
      active: true, screen: 'learn', topology: 'question', review: false,
      listItems: ['Помню', 'Трудно', 'Снова', 'Неясно'],
   });
});

test('canvas_hud.renderHudFrame renders learn card, bordered reveal, and 4-choice grade strictly inside 576x288 4-bit green palette without tofu', () => {
   const allowedColors = new Set<string>(Object.values(PALETTE));
   const assertCleanCanvas = (ops: DrawOp[]) => {
      expect(ops[0]).toEqual({ op: 'fillRect', x: 0, y: 0, w: HUD_WIDTH, h: HUD_HEIGHT, fill: PALETTE.G0 });
      for (const op of ops) {
         if (op.op === 'fillRect' || op.op === 'fill') expect(allowedColors.has(op.fill)).toBe(true);
         if (op.op === 'stroke') expect(allowedColors.has(op.stroke)).toBe(true);
         if (op.op === 'fillText') {
            expect(allowedColors.has(op.fill)).toBe(true);
            expect(op.x).toBeGreaterThanOrEqual(0);
            expect(op.x).toBeLessThan(HUD_WIDTH);
            expect(op.y).toBeGreaterThanOrEqual(0);
            expect(op.y).toBeLessThan(HUD_HEIGHT);
            expect(stripTofu(op.text)).toBe(op.text);
         }
      }
   };

   // 1. Learn Reveal (4 lines inside 2px bordered review box)
   const revealRec = createRecordingCtx();
   const revealFrame: Frame = {
      revision: 2,
      mode: 'learn',
      screen: 'learn',
      review: true,
      title: '🔥 Ответ · FSRS-6',
      lines: ['Строка 1 🧠', 'Строка 2 \uE0A0', 'Строка 3', 'Строка 4', 'Строка 5 обрезать'],
      footer: '1×: Оценить · 2×: Назад',
      page: 1,
      pages: 1,
   };
   renderHudFrame(revealRec.ctx, revealFrame);
   assertCleanCanvas(revealRec.ops);
   const revealTexts = revealRec.ops.filter(o => o.op === 'fillText');
   expect(revealTexts.map(o => o.text)).toEqual([
      'Ответ · FSRS-6',
      'Строка 1',
      'Строка 2',
      'Строка 3',
      'Строка 4',
      '1×: Оценить · 2×: Назад',
   ]);
   expect(revealRec.ops.some(o => o.op === 'stroke' && o.lineWidth === 2 && o.stroke === PALETTE.G4)).toBe(true);
   // All 4 body lines stay strictly above footer (y = 232) and inside the review card (y = 80..192)
   for (const bodyDraw of revealTexts.slice(1, 5)) {
      expect(bodyDraw.y).toBeGreaterThanOrEqual(94);
      expect(bodyDraw.y + 16).toBeLessThanOrEqual(190);
   }

   // 2. Learn Grade (max 2 prompt lines + 4 native choice rows + focus highlight)
   const gradeRec = createRecordingCtx();
   const els: CanvasMirrorElements = {
      screen: { dataset: {} },
      canvas: { hidden: true, getContext: () => gradeRec.ctx },
      empty: { hidden: false },
   };
   const gradeFrame: Frame = {
      revision: 3,
      mode: 'learn',
      screen: 'learn',
      title: 'Оценка · FSRS-6',
      lines: ['Выбери оценку памяти 🚀', 'Вторая строка подсказки', 'Лишняя третья строка'],
      listItems: GRADE_CHOICES,
      focusId: 'learn:grade:c1:hard',
      footer: '1×: Оценить · 2×: Назад',
      page: 1,
      pages: 1,
   };
   applyCanvasMirror(els, gradeFrame);
   assertCleanCanvas(gradeRec.ops);
   expect(els.screen.dataset.screen).toBe('learn');
   expect(els.screen.dataset.topology).toBe('question');
   expect(els.screen.dataset.review).toBe('false');
   expect(els.canvas.hidden).toBe(false);
   expect(els.empty.hidden).toBe(true);

   const gradeTexts = gradeRec.ops.filter(o => o.op === 'fillText');
   expect(gradeTexts.map(o => o.text)).toEqual([
      'Оценка · FSRS-6',
      'Выбери оценку памяти',
      'Вторая строка подсказки',
      '1×: Оценить · 2×: Назад',
      'Помню',
      'Трудно',
      'Снова',
      'Неясно',
   ]);
   // Exact focused item ('Трудно') gets bright G4 stroke, while all 4 choices stay strictly above footer y=232
   expect(gradeRec.ops.filter(o => o.op === 'stroke' && o.lineWidth === 1.5 && o.stroke === PALETTE.G4)).toHaveLength(1);
   const choiceDraws = gradeTexts.slice(4);
   for (const ch of choiceDraws) {
      expect(ch.y).toBeGreaterThanOrEqual(128);
      expect(ch.y + 13).toBeLessThan(232);
   }

   // DOM text mirror also updates cleanly for learn
   const domEls: MirrorElements = {
      screen: { dataset: {} },
      hdr: { hidden: true, textContent: '' },
      body: { hidden: true },
      left: { textContent: '' },
      right: { hidden: true, textContent: '' },
      foot: { hidden: true, textContent: '' },
      empty: { hidden: false },
   };
   applyMirror(domEls, revealFrame);
   expect(domEls.screen.dataset.screen).toBe('learn');
   expect(domEls.screen.dataset.review).toBe('true');
   expect(domEls.hdr.textContent).toBe('Ответ · FSRS-6');
});

test('learn gesture routing binds revision + interactionEpoch + session + targetId/listIndex/menuItemId and prevents stale grading', async () => {
   let now = 1000;
   const gestures: [number, Gesture, InputSource, number | null, GestureMeta | undefined][] = [];
   const events: string[] = [];
   const trace = new TraceRingBuffer(64, () => now);
   const dedup = createEventDedupState();

   let currentFrame: Frame = {
      protocol: 1,
      commands: { version: 2, session: SESSION },
      revision: 20,
      interactionEpoch: 5,
      mode: 'learn',
      screen: 'learn',
      title: 'Учёба · Карточка 1',
      lines: ['Что такое энтропия Шеннона?'],
      footer: '1×: Ответ · 2×: Назад',
      focusId: 'learn:card:c1',
      menuItems: LEARN_MENU_ITEMS,
      page: 1,
      pages: 2,
   };

   let gestureReply: () => Promise<{ ok: boolean; status: 'applied' | 'stale' }> = async () => ({ ok: true, status: 'applied' });
   let holdShow: PromiseWithResolvers<boolean> | null = null;
   const page: Page = {
      async snapshot() { return worn; },
      async start() { return true; },
      async show(frame) {
         if (holdShow && frame) return holdShow.promise;
         return true;
      },
      exit() { events.push('exit'); },
   };
   const link: Link = {
      async frame() { return currentFrame; },
      async gesture(rev, g, src, idx, meta) {
         gestures.push([rev, g, src, idx, meta]);
         return gestureReply();
      },
   };

   const lens = new Lens(page, () => {}, () => {}, () => now, { trace });
   lens.connect(link);
   await settle();
   now += 500;
   lens.tick();
   await settle();

   const dispatch = async (type: string, jsonData: Record<string, unknown>) => {
      handleEvent(
         evenHubEventFromJson({ type, jsonData }),
         lens,
         { overlay: o => lens.overlay(o), background: b => lens.visible(!b) },
         { trace, dedup, now: () => now },
      );
      await settle();
   };

   // 1. Card prompt: 1× tap reveals card, bound to rev=20, epoch=5, targetId='learn:card:c1'
   await dispatch('sysEvent', { eventType: Event.CLICK_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_GLASSES_R });
   expect(gestures.at(-1)?.slice(0, 4)).toEqual([20, 'select', 'glasses_r', null]);
   expect(gestures.at(-1)?.[4]).toMatchObject({
      session: SESSION,
      interactionEpoch: 5,
      targetId: 'learn:card:c1',
   });

   // 2. Scroll on body capture containerID=2 navigates multi-page card
   await dispatch('textEvent', { containerID: 2, containerName: 'body', eventType: Event.SCROLL_BOTTOM_EVENT });
   expect(gestures.at(-1)?.slice(0, 4)).toEqual([20, 'down', 'unknown', null]);
   expect(gestures.at(-1)?.[4]).toMatchObject({ interactionEpoch: 5, targetId: 'learn:card:c1' });

   // 3. Double-tap on learn sends 'back', NEVER 'exit'
   await dispatch('sysEvent', { eventType: Event.DOUBLE_CLICK_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_RING });
   expect(gestures.at(-1)?.slice(0, 4)).toEqual([20, 'back', 'ring', null]);
   expect(events).toEqual([]);

   // 4. Contextual menu item 6 ('Учёба') passes menuItemId=6; item 0 and 8 are dropped
   await dispatch('menuItemClickEvent', { itemID: 0 });
   await dispatch('menuItemClickEvent', { itemID: 8 });
   await dispatch('menuItemClickEvent', { itemID: 6 });
   expect(gestures.at(-1)?.slice(0, 4)).toEqual([20, 'menu', 'unknown', 6]);
   expect(gestures.at(-1)?.[4]).toMatchObject({
      session: SESSION,
      interactionEpoch: 5,
      menuItemId: 6,
   });

   // 5. Advance to Grade screen (rev=21, epoch=6, 4 choices)
   currentFrame = {
      protocol: 1,
      commands: { version: 2, session: SESSION },
      revision: 21,
      interactionEpoch: 6,
      mode: 'learn',
      screen: 'learn',
      title: 'Оценка · Карточка 1',
      lines: ['Оцени ответ'],
      listItems: GRADE_CHOICES,
      focusId: 'learn:grade:c1',
      menuItems: LEARN_MENU_ITEMS,
      page: 1,
      pages: 1,
   };
   now += 500;
   lens.tick();
   await settle();

   // Omitted protobuf 0 on listEvent selects index 0 ('Помню' -> 'learn:grade:c1:good') + deduplicates companion sysEvent
   await dispatch('listEvent', { containerID: 3, containerName: 'options' });
   now += 10;
   await dispatch('sysEvent', {});
   expect(gestures.at(-1)?.slice(0, 4)).toEqual([21, 'select', 'unknown', 0]);
   expect(gestures.at(-1)?.[4]).toMatchObject({
      session: SESSION,
      interactionEpoch: 6,
      targetId: 'learn:grade:c1:good',
      listIndex: 0,
   });

   // Selecting index 2 ('Снова') binds exact targetId='learn:grade:c1:again' + listIndex=2 + epoch=6
   now += 100;
   await dispatch('listEvent', { containerID: 3, eventType: Event.CLICK_EVENT, currentSelectItemIndex: 2 });
   expect(gestures.at(-1)?.slice(0, 4)).toEqual([21, 'select', 'unknown', 2]);
   expect(gestures.at(-1)?.[4]).toMatchObject({
      session: SESSION,
      interactionEpoch: 6,
      targetId: 'learn:grade:c1:again',
      listIndex: 2,
   });

   // 6. Stale tap protection: phone returns HTTP 409 / status:'stale' -> refreshes to next card, never replays grade!
   const nextCard: Frame = {
      protocol: 1,
      commands: { version: 2, session: SESSION },
      revision: 22,
      interactionEpoch: 7,
      mode: 'learn',
      screen: 'learn',
      title: 'Учёба · Карточка 2',
      lines: ['Следующая карточка'],
      focusId: 'learn:card:c2',
      page: 1,
      pages: 1,
   };
   let gestureCallsBefore = gestures.length;
   gestureReply = async () => {
      currentFrame = nextCard;
      throw new HttpError(409);
   };
   await dispatch('listEvent', { containerID: 3, eventType: Event.CLICK_EVENT, currentSelectItemIndex: 3 });
   expect(gestures.length).toBe(gestureCallsBefore + 1);
   expect(gestures.at(-1)?.[4]).toMatchObject({ interactionEpoch: 6, targetId: 'learn:grade:c1:unclear', listIndex: 3 });
   // Refreshed cleanly to Card 2 (epoch=7)
   expect(lens.activeLayout().topology).toBe('full');
   expect(lens.activeLayout().containers[0]!.content).toBe('Учёба · Карточка 2');

   // 7. Tap arriving mid-write while Card 3 is rendering is dropped (cannot grade Card 3 blindly!)
   holdShow = Promise.withResolvers<boolean>();
   currentFrame = {
      ...nextCard,
      revision: 23,
      interactionEpoch: 8,
      listItems: [{ id: 'good', label: 'Помню', targetId: 'learn:grade:c3:good' }],
   };
   now += 500;
   lens.tick();
   await settle();
   expect(lens.stateFlags().writing).toBe(true);
   const beforeMidWrite = gestures.length;
   await dispatch('listEvent', { containerID: 3, eventType: Event.CLICK_EVENT, currentSelectItemIndex: 0 });
   expect(gestures.length).toBe(beforeMidWrite);
   expect(trace.snapshot().some(e => e.dropReason === 'writing')).toBe(true);
   holdShow.resolve(true);
   await settle();
});

test('display() updates contextual menu 6 Учёба, uses zero-flicker upgrades between learn prompts, and defers BLE rebuilds during PTT dictation', async () => {
   const rebuilds: RebuildPageContainer[] = [];
   const upgrades: TextContainerUpgrade[] = [];
   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer(p: RebuildPageContainer) { rebuilds.push(p); return true; },
      async textContainerUpgrade(u: TextContainerUpgrade) { upgrades.push(u); return true; },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const page = display(bridge);
   expect(await page.start()).toBe(true);

   // resolveMenuItems accepts 1..=7 from phone and drops 0 / >7
   expect(resolveMenuItems({
      revision: 1, mode: 'learn', screen: 'learn', title: 'Учёба', lines: [], page: 1, pages: 1,
      menuItems: [
         { id: 0, name: 'Zero' },
         ...LEARN_MENU_ITEMS,
         { id: 8, name: 'Eight' },
      ],
   }).map(m => [m.id, m.name])).toEqual([
      [1, 'Домой'], [2, 'Запросы'], [3, 'Сессии'], [4, 'Уведомления'], [5, 'Carly'], [6, 'Учёба'],
   ]);

   const card1: Frame = {
      revision: 1, mode: 'learn', screen: 'learn', title: 'Учёба · L1',
      lines: ['Вопрос 1'], footer: '1×: Ответ · 2×: Назад', menuItems: LEARN_MENU_ITEMS, page: 1, pages: 2,
   };
   expect(await page.show(card1)).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(rebuilds[0]!.menuObject?.menuItems?.map(m => [m.itemID, m.itemName])).toEqual([
      [1, 'Домой'], [2, 'Запросы'], [3, 'Сессии'], [4, 'Уведомления'], [5, 'Carly'], [6, 'Учёба'],
   ]);
   expect(validateEvenHubPageContainer(rebuilds[0]!)).toEqual({ valid: true });

   // Same learn prompt topology (page 2) -> zero-flicker textContainerUpgrade!
   expect(await page.show({ ...card1, revision: 2, lines: ['Вопрос 1 · продолжение'], page: 2 })).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(upgrades.length).toBeGreaterThanOrEqual(1);

   // During active PTT dictation, switching to learn Grade (rebuild required) is deferred!
   page.setAudioActive!(true);
   const grade: Frame = {
      revision: 3, mode: 'learn', screen: 'learn', title: 'Оценка',
      lines: ['Как вспомнил?'], listItems: GRADE_CHOICES, menuItems: LEARN_MENU_ITEMS, page: 1, pages: 1,
   };
   expect(await page.show(grade)).toBe('deferred');
   expect(rebuilds).toHaveLength(1);

   // Once PTT ends, Grade rebuilds cleanly with SDK-valid ListContainer + menu 1..6
   page.setAudioActive!(false);
   expect(await page.show(grade)).toBe(true);
   expect(rebuilds).toHaveLength(2);
   expect(rebuilds[1]!.listObject).toHaveLength(1);
   expect(rebuilds[1]!.listObject![0]!.itemContainer?.itemName).toEqual(['Помню', 'Трудно', 'Снова', 'Неясно']);
   expect(validateEvenHubPageContainer(rebuilds[1]!)).toEqual({ valid: true });

   // Switching directly to a different card's Grade choices (same labels, different targetIds) triggers rebuild to reset cursor!
   const gradeCard2: Frame = {
      ...grade,
      revision: 4,
      listItems: GRADE_CHOICES.map(c => ({ ...c, targetId: c.targetId.replace('c1', 'c2') })),
   };
   expect(await page.show(gradeCard2)).toBe(true);
   expect(rebuilds).toHaveLength(3);
});
