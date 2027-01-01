import { waitForEvenAppBridge } from '@evenrealities/even_hub_sdk';
import manifest from '../app.json';
import { display, observe } from './even';
import { applyCanvasMirror, Lens } from './lens';
import { companion, HttpError, pair, TOKEN, WIDGET, type Frame, type Status, type Wear } from './protocol';
import { G2PttController } from './ptt';
import { exposeWindowTrace, TraceRingBuffer } from './trace';

const pairCard = document.querySelector<HTMLElement>('#pair-card')!;
const pairStatus = document.querySelector<HTMLElement>('#pair-status')!;
const form = document.querySelector<HTMLFormElement>('#pair-form')!;
const code = document.querySelector<HTMLInputElement>('#code')!;
const submit = document.querySelector<HTMLButtonElement>('#pair-submit')!;

const liveView = document.querySelector<HTMLElement>('#live-view')!;
const liveDot = document.querySelector<HTMLElement>('#live-dot')!;
const liveStatus = document.querySelector<HTMLElement>('#live-status')!;
const hwGlasses = document.querySelector<HTMLElement>('#hw-glasses')!;
const hwLink = document.querySelector<HTMLElement>('#hw-link')!;
const ringPill = document.querySelector<HTMLElement>('#ring-pill')!;

const hudScreen = document.querySelector<HTMLElement>('#hud-screen')!;
const hudCanvas = document.querySelector<HTMLCanvasElement>('#hud-canvas')!;
const hudEmpty = document.querySelector<HTMLElement>('#hud-empty')!;
const unpairBtn = document.querySelector<HTMLButtonElement>('#unpair')!;

const language = document.querySelector<HTMLButtonElement>('#language')!;
const labels = document.querySelectorAll<HTMLElement>('[data-en]');

const messages = {
   waiting: ['Ожидание Even Hub…', 'Waiting for Even Hub…'],
   failed: ['Откройте плагин заново в Even Hub.', 'Reopen the plugin in Even Hub.'],
   pair: ['Введите 6-значный код из Tern.', 'Enter the 6-digit code from Tern.'],
   pairing: ['Подключение…', 'Pairing…'],
   denied: ['Код не принят. Получите новый код в Tern.', 'Code rejected. Get a new code in Tern.'],
   expired: ['Связь с Tern отозвана. Введите новый код.', 'Pairing expired. Enter a new code.'],
   unavailable: ['Не удалось подключиться. Проверьте Tern и локальную сеть.', 'Could not pair. Check Tern and local network access.'],
   stale: ['Нет свежих данных Tern', 'No recent Tern data'],
   live: ['Проекция активна', 'Display live'],
} as const;

const wearLabels: Record<Wear, readonly [string, string]> = {
   worn: ['Надеты', 'Worn'],
   off: ['Нет сигнала ношения', 'Wear not detected'],
   case: ['В футляре', 'In case'],
   charging: ['Заряжаются', 'Charging'],
   unknown: ['Неизвестно', 'Unknown'],
   disconnected: ['Отключены', 'Disconnected'],
   background: ['На паузе', 'Paused'],
};

let english = false;
let paired = false;
let pairMsg: keyof typeof messages = 'waiting';
let pairKind = '';
let lastStatus: Status = { wear: 'unknown', ready: false, seen: 0, battery: null, ring: false };
let lastFresh = false;
let lastConnected = false;
let lastFrame: Frame | null = null;

function t(pairText: readonly [string, string]): string {
   return pairText[english ? 1 : 0];
}

function setPairStatus(key: keyof typeof messages, kind = '') {
   pairMsg = key;
   pairKind = kind;
   pairStatus.textContent = t(messages[key]);
   pairStatus.dataset.kind = kind;
}

function renderMirror(frame: Frame | null) {
   applyCanvasMirror({
      screen: hudScreen,
      canvas: hudCanvas,
      empty: hudEmpty,
   }, frame);
}

function renderLive() {
   if (!paired) return;
   const live = lastStatus.ready && lastFresh && lastStatus.seen > 0 && lastFrame?.mode !== 'idle';
   const stateKind = live ? 'live' : lastStatus.ready ? 'warn' : '';
   liveDot.dataset.kind = stateKind;
   liveStatus.dataset.kind = stateKind;
   liveStatus.textContent = live
      ? t(messages.live)
      : lastStatus.ready
         ? t(messages.stale)
         : t(wearLabels[lastStatus.wear]);

   const wearText = t(wearLabels[lastStatus.wear]);
   hwGlasses.textContent = lastStatus.battery !== null ? `${wearText} · ${lastStatus.battery}%` : wearText;
   hwLink.textContent = lastConnected
      ? (english ? 'Connected' : 'Подключено')
      : (english ? 'Open Tern on phone' : 'Откройте Tern');
   hwLink.dataset.kind = lastConnected ? 'live' : 'warn';
   ringPill.hidden = !lastStatus.ring;
   renderMirror(lastFrame);
}

function showUnpaired(key: keyof typeof messages, kind = '', showForm = true) {
   paired = false;
   lastFrame = null;
   liveView.hidden = true;
   pairCard.hidden = false;
   form.hidden = !showForm;
   ringPill.hidden = true;
   setPairStatus(key, kind);
}

language.onclick = () => {
   english = !english;
   document.documentElement.lang = english ? 'en' : 'ru';
   language.lang = english ? 'ru' : 'en';
   language.textContent = english ? 'RU' : 'EN';
   labels.forEach(label => {
      label.dataset.ru ??= label.textContent ?? '';
      label.textContent = english ? label.dataset.en! : label.dataset.ru;
   });
   setPairStatus(pairMsg, pairKind);
   renderLive();
};

code.addEventListener('input', () => {
   const digits = code.value.replace(/\D/g, '').slice(0, 6);
   if (code.value !== digits) code.value = digits;
});

async function start() {
   const trace = new TraceRingBuffer();
   exposeWindowTrace(trace, window as unknown as Record<string, unknown>);

   const bridge = await waitForEvenAppBridge();
   const preview = location.origin === 'http://127.0.0.1:47621';

   function report(status: Status, fresh: boolean, frame: Frame | null, connected: boolean) {
      lastConnected = connected;
      lastStatus = status;
      lastFresh = fresh;
      lastFrame = frame;
      renderLive();
   }

   async function clearCredentials() {
      const results = await Promise.allSettled([
         bridge.setLocalStorage(TOKEN, ''),
         bridge.setLocalStorage(WIDGET, ''),
      ]);
      return results.every(result => result.status === 'fulfilled' && result.value);
   }

   // Astra v3 §5 Hybrid Native-First driver (instant native containers + async 24x24 terminal.png)
   // with 1:1 Phone Mirror parity via applyCanvasMirror() and M3.1 G2 PTT support.
   const page = display(bridge, { trace });
   const ptt = new G2PttController(
      bridge,
      {
         waitForIdle: () => page.waitForIdle ? page.waitForIdle() : Promise.resolve(),
         setAudioActive: active => page.setAudioActive?.(active),
      },
      trace,
   );

   const lens = new Lens(
      page,
      () => {
         showUnpaired('expired', 'error', true);
         submit.disabled = true;
         void clearCredentials()
            .then(ok => { if (!ok) setPairStatus('failed', 'error'); })
            .finally(() => { submit.disabled = false; });
      },
      report,
      Date.now,
      { trace, ptt, bridgeReady: true },
   );

   observe(bridge, lens, document, window, undefined, trace);

   function connect(token: string) {
      paired = true;
      pairCard.hidden = true;
      liveView.hidden = false;
      lastFresh = false;
      lastConnected = false;
      lastFrame = null;
      renderLive();
      lens.connect(companion(token, preview ? undefined : manifest.version));
   }

   unpairBtn.onclick = async () => {
      if (unpairBtn.disabled) return;
      unpairBtn.disabled = true;
      lens.disconnect();
      try {
         const ok = await clearCredentials();
         showUnpaired(ok ? 'pair' : 'failed', ok ? '' : 'error', true);
      } finally {
         unpairBtn.disabled = false;
      }
   };

   form.onsubmit = async event => {
      event.preventDefault();
      const pin = code.value.replace(/\D/g, '');
      code.value = pin;
      if (submit.disabled || form.hidden || !form.reportValidity()) return;
      submit.disabled = true;
      code.disabled = true;
      setPairStatus('pairing');
      try {
         connect(await pair(bridge, pin, preview ? undefined : 1));
      } catch (error) {
         setPairStatus(error instanceof HttpError && error.status === 401 ? 'denied' : 'unavailable', 'error');
      } finally {
         code.value = '';
         code.disabled = false;
         submit.disabled = false;
      }
   };

   const [token, widget] = await Promise.all([bridge.getLocalStorage(TOKEN), bridge.getLocalStorage(WIDGET)]);
   if (token && widget && token !== widget) connect(token);
   else showUnpaired('pair', '', true);
}

void start().catch(() => showUnpaired('failed', 'error', false));
